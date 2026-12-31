// Run only in the clicked frame's isolated world. Keep the Blob there, so
// even a 64 MiB image never becomes a single JSON runtime message.
export async function stageImage(key, source, page, targetId, limit, chunkSize) {
  if (page && location.href !== page) return null;
  const matches = img => img && (source ? (img.currentSrc || img.src) === source : img === target);
  let target;
  try { target = globalThis.browser?.menus?.getTargetElement?.(targetId); } catch { /* stale target */ }
  const img = matches(target) ? target : source && Array.from(document.images).find(matches);
  let blob;
  try {
    // Firefox may omit srcUrl for a revoked blob. Its element can still
    // have readable pixels, but the empty URL would fetch the page itself.
    if (!source) throw new Error();
    const response = await fetch(source, {
      cache: "force-cache", credentials: "same-origin", signal: AbortSignal.timeout(12000),
    });
    if (!response.ok || !response.body) throw new Error();
    const reader = response.body.getReader();
    const parts = [];
    let size = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.length;
      if (size > limit) {
        await reader.cancel();
        return { error: "too-large" };
      }
      parts.push(value);
    }
    if (!size || !/^(image\/|application\/octet-stream)/i.test(response.headers.get("content-type") ?? "")) {
      throw new Error();
    }
    blob = new Blob(parts);
  } catch {
    if (!matches(img) || !img.naturalWidth || !img.naturalHeight ||
        img.naturalWidth * img.naturalHeight > 32 * 1024 * 1024) return null;
    try {
      const canvas = document.createElement("canvas");
      canvas.width = img.naturalWidth;
      canvas.height = img.naturalHeight;
      canvas.getContext("2d").drawImage(img, 0, 0);
      blob = await new Promise(resolve => canvas.toBlob(resolve, "image/png"));
    } catch {
      // The browser may forbid reading pixels from a cross-origin canvas.
      return null;
    }
  }
  if (!blob?.size) return null;
  if (blob.size > limit) return { error: "too-large" };
  // Keep the captured Blob in this execution. Firefox may use a fresh
  // script global for a subsequent executeScript call in the same frame.
  const port = (globalThis.browser ?? chrome).runtime.connect({ name: key });
  port.onMessage.addListener(async offset => {
    try {
      const reader = new FileReader();
      const encoded = await new Promise((resolve, reject) => {
        reader.onload = () => resolve(reader.result);
        reader.onerror = () => reject(reader.error);
        reader.readAsDataURL(blob.slice(offset, offset + chunkSize));
      });
      port.postMessage(encoded.slice(encoded.indexOf(",") + 1));
    } catch {
      port.disconnect();
    }
  });
  port.postMessage({ size: blob.size });
  return { connected: true };
}

const chunkSize = 384 * 1024;
const maxSize = 64 * 1024 * 1024;

// Fall back only before opening the native port. A lost reply must never
// repeat a save or pin that may have already succeeded.
export async function transferImage(api, host, info, tab, header) {
  const source = info.srcUrl ?? "";
  const url = typeof source === "string" && URL.parse(source);
  if (!Number.isInteger(tab?.id) || tab.id < 0 || !api.runtime.connectNative) return null;
  if (source ? !url || url.username || url.password || !/^(https?:|blob:|data:)$/.test(url.protocol) ||
      (url.protocol === "data:" && !/^data:image\//i.test(source)) : info.targetElementId == null) return null;
  const frame = info.frameId ?? 0;
  const page = frame ? info.frameUrl : tab.url ?? info.pageUrl;
  const key = crypto.randomUUID();
  return new Promise((resolve, reject) => {
    let content, native, size, timer;
    let offset = 0;
    let waiting = false;
    let done = false;
    function finish(reply, error) {
      if (done) return;
      done = true;
      clearTimeout(timer);
      api.runtime.onConnect.removeListener(accept);
      if (error) reject(new Error(error));
      else resolve(reply);
      content?.disconnect();
      native?.disconnect();
    }
    function accept(port) {
      if (port.name !== key || port.sender?.tab?.id !== tab.id || port.sender.frameId !== frame) return;
      api.runtime.onConnect.removeListener(accept);
      content = port;
      content.onDisconnect.addListener(() => {
        if (offset !== size) finish(null, "image-failed");
      });
      content.onMessage.addListener(message => {
        try {
          if (done) return;
          if (!native) {
            size = message?.size;
            if (!Number.isSafeInteger(size) || size < 1 || size > maxSize) return finish(null, "too-large");
            native = api.runtime.connectNative(host);
            native.onDisconnect.addListener(() => {
              finish(null, api.runtime.lastError?.message || native.error?.message || "uncertain-result");
            });
            native.onMessage.addListener(reply => {
              if (reply?.offset === undefined) {
                if (reply == null) return finish(null, "uncertain-result");
                return finish(reply);
              }
              if (waiting || reply.offset !== offset || offset >= size) return finish(null, "invalid-request");
              waiting = true;
              try { content.postMessage(offset); } catch { finish(null, "image-failed"); }
            });
            native.postMessage(header(size, /^https?:$/.test(url?.protocol) ? source : null));
          } else {
            if (!waiting || typeof message !== "string") return finish(null, "invalid-request");
            waiting = false;
            offset += Math.min(chunkSize, size - offset);
            native.postMessage(message);
          }
        } catch (error) {
          finish(null, error.message || "uncertain-result");
        }
      });
    }
    timer = setTimeout(() => finish(null, native ? "uncertain-result" : "image-failed"), 90000);
    api.runtime.onConnect.addListener(accept);
    api.scripting.executeScript({
      target: { tabId: tab.id, frameIds: [frame] }, injectImmediately: true, func: stageImage,
      args: [key, source, page ?? null, info.targetElementId ?? null, maxSize, chunkSize],
    }).then(([injection]) => {
      if (!content && !injection?.result?.connected) finish(null, injection?.result?.error);
    }).catch(() => { if (!content) finish(null); });
  });
}
