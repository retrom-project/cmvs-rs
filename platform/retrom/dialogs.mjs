// Custom self-drawn DOM overlay for CMVS/CVNS text/comment input dialogs.
// Never uses browser native alert/confirm/prompt.
export function createDialogController(canvas, submitAnswer) {
  let activeOverlay = null;
  let activeId = null;

  function close() {
    if (!activeOverlay) return;
    const node = activeOverlay;
    activeOverlay = null;
    activeId = null;
    node.remove();
  }

  function openCommentDialog(spec) {
    close();
    const doc = canvas.ownerDocument || document;
    const host = canvas.parentElement || doc.body;
    const overlay = doc.createElement("div");
    overlay.setAttribute("role", "dialog");
    overlay.setAttribute("aria-modal", "true");
    overlay.setAttribute("aria-label", "Save comment input");
    overlay.dataset.cmvsDialog = "comment-input";
    overlay.style.cssText = [
      "position:fixed",
      "inset:0",
      "z-index:2147483640",
      "display:flex",
      "align-items:center",
      "justify-content:center",
      "background:rgba(10,12,18,0.68)",
      "backdrop-filter:blur(2px)",
      "padding:16px",
      "box-sizing:border-box",
    ].join(";");

    const panel = doc.createElement("div");
    panel.style.cssText = [
      "width:min(92vw,420px)",
      "background:#171a24",
      "color:#f2f5ff",
      "border:1px solid rgba(255,255,255,0.22)",
      "border-radius:10px",
      "box-shadow:0 16px 40px rgba(0,0,0,0.5)",
      "padding:18px 20px",
      "font:15px/1.45 system-ui,-apple-system,sans-serif",
      "box-sizing:border-box",
    ].join(";");

    const heading = doc.createElement("div");
    heading.textContent = "输入备注 / 文本";
    heading.style.cssText = "font-size:16px;font-weight:600;margin-bottom:10px;";

    const input = doc.createElement("input");
    input.type = "text";
    input.autocomplete = "off";
    input.enterKeyHint = "done";
    input.value = typeof spec.initial === "string" ? spec.initial : "";
    if (Number.isInteger(spec.maxChars) && spec.maxChars > 0) {
      input.maxLength = spec.maxChars;
    }
    input.style.cssText = [
      "width:100%",
      "padding:9px 11px",
      "border-radius:6px",
      "border:1px solid rgba(255,255,255,0.28)",
      "background:#0f121a",
      "color:#ffffff",
      "font:15px/1.4 system-ui,-apple-system,sans-serif",
      "box-sizing:border-box",
      "outline:none",
    ].join(";");

    const actions = doc.createElement("div");
    actions.style.cssText = "display:flex;justify-content:flex-end;gap:8px;margin-top:14px;";

    const cancelBtn = doc.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.textContent = "取消";
    cancelBtn.style.cssText = [
      "padding:7px 14px",
      "border-radius:6px",
      "border:1px solid rgba(255,255,255,0.25)",
      "background:transparent",
      "color:#d6dcef",
      "cursor:pointer",
      "font:14px system-ui,-apple-system,sans-serif",
    ].join(";");

    const confirmBtn = doc.createElement("button");
    confirmBtn.type = "button";
    confirmBtn.textContent = "确定";
    confirmBtn.style.cssText = [
      "padding:7px 16px",
      "border-radius:6px",
      "border:none",
      "background:#4b7bec",
      "color:#ffffff",
      "font-weight:600",
      "cursor:pointer",
      "font:14px system-ui,-apple-system,sans-serif",
    ].join(";");

    const finish = accept => {
      if (activeOverlay !== overlay) return;
      const id = activeId;
      const value = accept ? input.value : null;
      close();
      submitAnswer(id, value);
      canvas.focus({preventScroll: true});
    };

    cancelBtn.addEventListener("click", () => finish(false));
    confirmBtn.addEventListener("click", () => finish(true));
    overlay.addEventListener("pointerdown", event => {
      if (event.target === overlay) {
        event.preventDefault();
        finish(false);
      }
    });
    input.addEventListener("keydown", event => {
      event.stopPropagation();
      if (event.isComposing || event.keyCode === 229) return;
      if (event.key === "Enter") {
        event.preventDefault();
        if (!event.repeat) finish(true);
      } else if (event.key === "Escape") {
        event.preventDefault();
        if (!event.repeat) finish(false);
      }
    });
    input.addEventListener("keyup", event => event.stopPropagation());

    actions.append(cancelBtn, confirmBtn);
    panel.append(heading, input, actions);
    overlay.append(panel);
    host.append(overlay);

    activeOverlay = overlay;
    activeId = spec.id;
    input.focus({preventScroll: true});
    input.select();
  }

  return {
    openCommentDialog,
    isOpen: () => activeOverlay !== null,
    close,
  };
}
