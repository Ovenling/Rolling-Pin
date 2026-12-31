import { transferImage } from "./image.mjs";
import { captureToastPlacement, showToast } from "./toast.mjs";

const api = globalThis.browser ?? globalThis.chrome;
const menus = api.menus ?? api.contextMenus;
const host = "ing.ovenl.rolling_pin";
const menuId = "pin-image";

api.runtime.onInstalled.addListener(async () => {
  try {
    await menus.removeAll();
    menus.create({
      id: menuId,
      title: "Pin image with Rolling Pin",
      contexts: ["image"],
    }, () => {
      if (api.runtime.lastError) console.error("Couldn’t register the Rolling Pin context menu.");
    });
  } catch {
    console.error("Couldn’t update the Rolling Pin context menu.");
  }
});

menus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== menuId) return;
  const placement = capturePlacement(info, tab);
  const message = await pinImage(info, tab);
  const target = await placement;
  if (target) await inject(tab.id, target.frameId, showToast, [message, target.placement]);
});

async function pinImage(info, tab) {
  try {
    let reply = await transferImage(api, host, info, tab, size => ({ type: "pin-image-bytes", size }));
    if (reply === null) {
      const value = info.srcUrl;
      const url = typeof value === "string" && URL.parse(value);
      if (!url?.hostname || !["http:", "https:"].includes(url.protocol) || url.username || url.password) {
        return "Choose an image with an HTTP or HTTPS source URL.";
      }
      reply = await api.runtime.sendNativeMessage(host, { type: "pin-image", url: value });
    }
    if (reply?.ok === true && typeof reply.pin_id === "string" && reply.pin_id.trim()) {
      return "Image pinned with Rolling Pin.";
    }
    if (reply?.ok === false && typeof reply.error === "string" && reply.error.trim()) {
      return reply.error.trim().slice(0, 240);
    }
  } catch (error) {
    if (error?.message === "too-large") return "This image exceeds the 64 MiB limit.";
    if (/no such native application|host not found|failed to start native messaging host|access.*forbidden|does not have permission/i.test(error?.message)) {
      const options = api.menus ? "" : ` --chrome-id ${api.runtime.id}`;
      return `Connect this browser to Rolling Pin first. Run rolling-pin-browser-host install${options}.`;
    }
  }
  return "Couldn’t confirm that Rolling Pin created a pin. Check the desktop before retrying.";
}

async function capturePlacement(info, tab) {
  const tabId = tab?.id;
  if (!Number.isInteger(tabId) || tabId < 0) return null;
  const frameId = info.frameId ?? 0;
  const pageUrl = tab.url ?? info.pageUrl ?? null;
  const documentToken = crypto.randomUUID();
  const placement = await inject(tabId, frameId, captureToastPlacement, [
    documentToken,
    frameId === 0 ? pageUrl : info.frameUrl ?? null,
    info.targetElementId ?? null,
    info.srcUrl ?? null,
  ]);
  if (frameId === 0 || placement?.anchor) {
    return placement && { frameId, placement };
  }
  const topPlacement = await inject(tabId, 0, captureToastPlacement, [documentToken, pageUrl, null, null]);
  return topPlacement ? { frameId: 0, placement: topPlacement } : null;
}

async function inject(tabId, frameId, func, args) {
  try {
    const [injection] = await api.scripting.executeScript({
      target: { tabId, frameIds: [frameId] },
      injectImmediately: true,
      func,
      args,
    });
    return injection?.result ?? null;
  } catch {
    // Browsers can deny script access to privileged pages and cross-origin frames.
    return null;
  }
}
