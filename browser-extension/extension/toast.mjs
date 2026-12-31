// executeScript copies these functions into the tab's isolated world.
export function captureToastPlacement(documentToken, pageUrl, targetElementId, sourceUrl) {
  if (!document.documentElement || (pageUrl && location.href !== pageUrl)) return null;
  const view = globalThis.rollingPinFeedback ??= { documentToken };
  const target = targetElementId == null ? null : globalThis.browser?.menus?.getTargetElement(targetElementId);
  const image = target ?? (sourceUrl && Array.from(document.images).find((element) => (
    (element.currentSrc || element.src) === sourceUrl
  )));
  const rect = image ? image.getBoundingClientRect() : null;
  let anchor = null;
  if (rect) {
    const left = Math.max(0, rect.left);
    const top = Math.max(0, rect.top);
    const right = Math.min(innerWidth, rect.right);
    const bottom = Math.min(innerHeight, rect.bottom);
    if (right > left && bottom > top) {
      anchor = { x: scrollX + (left + right) / 2, y: scrollY + (top + bottom) / 2 };
    }
  }
  return { documentToken: view.documentToken, anchor };
}

export function showToast(message, { documentToken, anchor }) {
  const view = globalThis.rollingPinFeedback;
  const root = document.documentElement;
  if (!root || view?.documentToken !== documentToken) return false;

  view.toast?.remove();
  const host = document.createElement("div");
  host.setAttribute("data-rolling-pin-feedback", "");
  const placement = anchor && {
    x: anchor.x - scrollX,
    y: anchor.y - scrollY,
  };
  const nearImage = placement && placement.x >= 0 && placement.x <= innerWidth
    && placement.y >= 0 && placement.y <= innerHeight;
  for (const [name, value] of Object.entries({
    all: "initial",
    display: "block",
    position: "fixed",
    ...(nearImage ? { left: "0", top: "0" } : { right: "16px", bottom: "16px" }),
    "z-index": "2147483647",
    "pointer-events": "none",
  })) {
    host.style.setProperty(name, value, "important");
  }

  const shadow = host.attachShadow({ mode: "closed" });
  const toast = document.createElement("div");
  toast.setAttribute("role", "status");
  Object.assign(toast.style, {
    background: "#262126",
    border: "1px solid #786c75",
    borderRadius: "10px",
    boxShadow: "0 4px 16px #0005",
    boxSizing: "border-box",
    color: "#fff8f2",
    font: "500 16px/1.4 system-ui, sans-serif",
    maxWidth: "min(26rem, calc(100vw - 32px))",
    overflowWrap: "anywhere",
    padding: "10px 14px",
    width: "max-content",
  });
  toast.textContent = message;
  shadow.append(toast);
  (document.fullscreenElement ?? root).append(host);
  view.toast = host;

  if (nearImage) {
    const { width, height } = host.getBoundingClientRect();
    const place = (point, size, limit) => {
      const after = point + 12;
      const before = point - 12 - size;
      const maximum = limit - size - 8;
      return Math.max(8, Math.min(after <= maximum ? after : before, maximum));
    };
    host.style.setProperty("left", `${place(placement.x, width, innerWidth)}px`, "important");
    host.style.setProperty("top", `${place(placement.y, height, innerHeight)}px`, "important");
  }

  if (!matchMedia("(prefers-reduced-motion: reduce)").matches) {
    toast.animate([{ opacity: 0, transform: "translateY(4px)" }, { opacity: 1, transform: "translateY(0)" }], {
      duration: 160,
      easing: "ease-out",
    });
  }
  setTimeout(() => {
    host.remove();
    if (view.toast === host) view.toast = null;
  }, 4000);
  return true;
}
