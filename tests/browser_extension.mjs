import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { runInNewContext } from "node:vm";
import { test } from "node:test";

const source = new URL("../browser-extension/extension/", import.meta.url);
const host = "ing.ovenl.rolling_pin";
const tab = { id: 42, url: "https://example.com/page" };
const image = {
  menuItemId: "pin-image",
  srcUrl: "https://cdn.example.com/image.webp",
  linkUrl: "https://example.com/link",
  frameId: 0,
  targetElementId: 7,
};

test("both MV3 packages share code and icons without persistent site access", async (t) => {
  const output = await mkdtemp(join(tmpdir(), "rolling-pin-extensions-"));
  t.after(() => rm(output, { recursive: true, force: true }));
  execFileSync("python3", [fileURLToPath(new URL("../build.py", source)), "--out", output]);
  const read = (browser, path) => readFile(join(output, browser, path));

  for (const browser of ["firefox", "chrome"]) {
    const manifest = JSON.parse(await read(browser, "manifest.json"));
    const firefox = browser === "firefox";
    assert.equal(manifest.manifest_version, 3);
    assert.deepEqual(manifest.permissions.sort(), [
      "activeTab", firefox ? "menus" : "contextMenus", "nativeMessaging", "scripting",
    ]);
    assert.equal(manifest.host_permissions, undefined);
    assert.equal(manifest.content_scripts, undefined);
    assert.equal(manifest.action, undefined);
    if (firefox) {
      const gecko = manifest.browser_specific_settings.gecko;
      assert.equal(gecko.id, "rolling_pin@ovenl.ing");
      assert.equal(gecko.strict_min_version, "140.0");
      assert.deepEqual(gecko.data_collection_permissions.required, ["websiteContent"]);
      assert.deepEqual(manifest.background, { scripts: ["background.mjs"], type: "module" });
    } else {
      assert.equal(manifest.browser_specific_settings, undefined);
      assert.deepEqual(manifest.background, { service_worker: "background.mjs", type: "module" });
    }
    for (const script of ["background.mjs", "toast.mjs"]) {
      assert.deepEqual(await read(browser, script), await readFile(new URL(script, source)));
    }
    assert.deepEqual(Object.keys(manifest.icons ?? {}), ["16", "32", "64"]);
    for (const [size, path] of Object.entries(manifest.icons)) {
      const png = await read(browser, path);
      assert.equal(png.subarray(0, 8).toString("hex"), "89504e470d0a1a0a", path);
      assert.equal(png.readUInt32BE(16), Number(size), path);
      assert.equal(png.readUInt32BE(20), Number(size), path);
    }
  }
});

const chromeId = "abcdefghijklmnopabcdefghijklmnop";

async function setup(t, { chrome = false, nativeReply, inject } = {}) {
  const menus = [];
  const requests = [];
  const scripts = [];
  let install;
  let click;
  t.mock.method(console, "error", () => {});
  const namespace = chrome ? "chrome" : "browser";
  globalThis[namespace] = {
    [chrome ? "contextMenus" : "menus"]: {
      async removeAll() { menus.length = 0; },
      create(menu) { menus.push(menu); },
      onClicked: { addListener(listener) { click = listener; } },
    },
    runtime: {
      id: chrome ? chromeId : "rolling_pin@ovenl.ing",
      onInstalled: { addListener(listener) { install = listener; } },
      async sendNativeMessage(name, request) {
        requests.push({ name, request });
        return nativeReply ? nativeReply() : { ok: true, pin_id: "a-pin-id" };
      },
    },
    scripting: {
      async executeScript(script) {
        scripts.push(script);
        return inject ? inject(script) : [{ result: { documentToken: "example", anchor: { x: 10, y: 20 } } }];
      },
    },
  };
  t.after(() => { delete globalThis[namespace]; });
  await import(new URL(`background.mjs?test=${encodeURIComponent(t.name)}`, source));
  return { install, click, menus, requests, scripts };
}

for (const browser of ["Firefox", "Chrome"]) {
  test(`${browser} registers one image action across installs and updates`, async (t) => {
    const { install, menus } = await setup(t, { chrome: browser === "Chrome" });
    await install();
    await install();
    assert.deepEqual(menus, [{
      id: "pin-image",
      title: "Pin image with Rolling Pin",
      contexts: ["image"],
    }]);
  });
}

test("Chrome pins the source of a linked image and locates it without Firefox APIs", async (t) => {
  const { click, scripts, requests } = await setup(t, { chrome: true });
  await click({ ...image, targetElementId: undefined }, tab);
  assert.deepEqual(requests, [{ name: host, request: { type: "pin-image", url: image.srcUrl } }]);
  assert.equal(scripts.length, 2);
  const { func, args } = scripts[0];
  assert.deepEqual(args.slice(1), [tab.url, null, image.srcUrl]);
  const element = {
    currentSrc: image.srcUrl,
    getBoundingClientRect: () => ({ left: 40, top: 20, right: 60, bottom: 80 }),
  };
  const capture = runInNewContext(`(${func})`, {
    document: { documentElement: {}, images: [element] }, location: { href: tab.url },
    innerWidth: 800, innerHeight: 600, scrollX: 0, scrollY: 8,
  });
  const { anchor } = capture(...args);
  assert.deepEqual({ ...anchor }, { x: 50, y: 58 });
  assert.match(scripts[1].args[0], /Image pinned with Rolling Pin/);
});

test("Chrome shows its actual extension ID when the host registration is missing", async (t) => {
  const { click, requests, scripts } = await setup(t, {
    chrome: true,
    nativeReply() { throw new Error("Specified native messaging host not found."); },
  });
  await click(image, tab);
  assert.equal(requests.length, 1);
  assert.ok(scripts[1].args[0].includes(`rolling-pin-browser-host install --chrome-id ${chromeId}`));
});

test("Chrome keeps a single pin request even when tab injection is denied", async (t) => {
  const { click, scripts, requests } = await setup(t, {
    chrome: true,
    inject() { throw new Error("Cannot access contents of the page"); },
  });
  await click(image, tab);
  assert.equal(requests.length, 1);
  assert.equal(scripts.length, 1);
});

test("linked images send their source URL and show success after confirmation", async (t) => {
  const { click, scripts, requests } = await setup(t);
  await click(image, tab);
  assert.deepEqual(requests, [{ name: host, request: { type: "pin-image", url: image.srcUrl } }]);
  assert.equal(scripts.length, 2);
  assert.deepEqual(scripts[0].target, { tabId: tab.id, frameIds: [0] });
  assert.match(scripts[1].args[0], /Image pinned with Rolling Pin/);
});

test("ignores other menu IDs and rejects unsupported source URLs without sending their link", async (t) => {
  const { click, scripts, requests } = await setup(t);
  await click({ ...image, menuItemId: "another-item" }, tab);
  assert.deepEqual(scripts, []);
  for (const srcUrl of [undefined, "blob:https://example.com/id", "data:image/png,foo", "file:///image.png", "https://user:password@example.com/image"]) {
    await click({ ...image, srcUrl }, tab);
    assert.match(scripts.at(-1).args[0], /HTTP or HTTPS/);
  }
  assert.deepEqual(requests, []);
});

test("if Firefox denies access to the image's frame, use the top-frame corner", async (t) => {
  const { click, scripts, requests } = await setup(t, {
    inject({ target }) {
      if (target.frameIds[0] === 5) throw new Error("Missing host permission");
      return [{ result: { documentToken: "top-document", anchor: null } }];
    },
  });
  await click({ ...image, frameId: 5, frameUrl: "https://cdn.example.com/iframe" }, tab);
  assert.equal(requests.length, 1);
  assert.deepEqual(scripts.map(({ target }) => target.frameIds[0]), [5, 0, 0]);
  assert.equal(scripts[2].args[1].anchor, null);
});

test("reports missing host setup without retrying a pin", async (t) => {
  const { click, requests, scripts } = await setup(t, {
    nativeReply() { throw new Error("No such native application ing.ovenl.rolling_pin"); },
  });
  await click(image, tab);
  assert.equal(requests.length, 1);
  assert.match(scripts[1].args[0], /rolling-pin-browser-host install/);
});

test("shows the host's failure and requires a pin ID before confirming success", async (t) => {
  const replies = [{ ok: false, error: "Could not read this image." }, { ok: true }];
  const { click, scripts } = await setup(t, { nativeReply: () => replies.shift() });
  await click(image, tab);
  assert.equal(scripts.at(-1).args[0], "Could not read this image.");
  await click(image, tab);
  assert.match(scripts.at(-1).args[0], /Couldn’t confirm/);
});

test("keeps feedback on the clicked document even on an ordinary HTTP page", async (t) => {
  const { click, scripts } = await setup(t);
  const httpTab = { ...tab, url: "http://example.com/page" };
  await click(image, httpTab);
  const { func, args } = scripts[0];
  const globals = { document: { documentElement: {} }, location: { href: httpTab.url }, crypto: {} };
  const capture = Function("globalThis", "document", "location", "crypto", `return (${func})`)(
    globals, globals.document, globals.location, globals.crypto,
  );
  const placement = capture(args[0], args[1], null, null);
  assert.equal(typeof placement.documentToken, "string");
  assert.equal(capture("different-token", args[1], null, null).documentToken, placement.documentToken);
  globals.location.href = "http://example.com/other-page";
  assert.equal(capture(args[0], args[1], null, null), null);
});

test("image transfers pace chunks by acknowledgement and never replay a lost save", async () => {
  const { transferImage } = await import("../browser-extension/extension/image.mjs");
  const events = () => ({
    addListener(fn) { this.listener = fn; },
    removeListener() { delete this.listener; },
    fire(value) { this.listener?.(value); },
  });
  for (const lost of [false, true]) {
    const chunks = [];
    const onConnect = events();
    const port = () => ({ onMessage: events(), onDisconnect: events(), disconnect() {} });
    const content = port();
    const native = port();
    const size = 393217;
    const api = {
      scripting: { async executeScript({ args }) {
        onConnect.fire({ ...content, name: args[0], sender: { tab: { id: 3 }, frameId: 1 } });
        content.onMessage.fire({ size });
        return [{ result: { connected: true } }];
      } },
      runtime: { onConnect, connectNative: () => native },
    };
    content.postMessage = offset => content.onMessage.fire("chunk-" + offset);
    native.postMessage = value => {
      chunks.push(value);
      if (chunks.length < 3) native.onMessage.fire({ offset: (chunks.length - 1) * 393216 });
      else if (lost) native.onDisconnect.fire();
      else native.onMessage.fire({ saved: true });
    };
    const pending = transferImage(api, "test", { srcUrl: "blob:https://example.org/image", frameId: 1 },
      { id: 3 }, (size, url) => ({ size, url }));
    if (lost) await assert.rejects(pending, /uncertain-result/);
    else assert.deepEqual(await pending, { saved: true });
    assert.deepEqual(chunks, [{ size, url: null }, "chunk-0", "chunk-393216"]);
    assert.equal(onConnect.listener, undefined);
  }
});
