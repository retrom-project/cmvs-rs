// Pointer, wheel, and keyboard input mapping for CMVS/CVNS logical screen coordinates.
const KEY_CODES = {
  Backspace: 20,
  Tab: 21,
  Enter: 22,
  NumpadEnter: 22,
  ShiftLeft: 23,
  ShiftRight: 23,
  ControlLeft: 24,
  ControlRight: 24,
  Escape: 25,
  Space: 26,
  PageUp: 27,
  PageDown: 28,
  End: 29,
  Home: 30,
  Insert: 31,
  Delete: 32,
  ArrowUp: 33,
  ArrowDown: 34,
  ArrowLeft: 35,
  ArrowRight: 36,
  NumpadMultiply: 47,
  NumpadAdd: 48,
  NumpadSubtract: 49,
  NumpadDecimal: 50,
  NumpadDivide: 51,
  Semicolon: 112,
  Equal: 113,
  Comma: 114,
  Minus: 115,
  Period: 116,
  Slash: 117,
  Backquote: 118,
  BracketLeft: 119,
  Backslash: 120,
  BracketRight: 121,
  Quote: 122,
};
for (let i = 0; i < 10; i++) {
  KEY_CODES["Numpad" + i] = 37 + i;
  KEY_CODES["Digit" + i] = 76 + i;
}
for (let i = 1; i <= 24; i++) KEY_CODES["F" + i] = 51 + i;
for (let i = 0; i < 26; i++) KEY_CODES["Key" + String.fromCharCode(65 + i)] = 86 + i;

// DOM buttons bitmask order: left(0)->1, right(1)->3, middle(2)->2, back(3)->6, forward(4)->7.
const MOUSE_BUTTON_CODES = [1, 3, 2, 6, 7];

function buttonIndexToMaskBit(button) {
  switch (button) {
    case 0: return 1; // left
    case 1: return 4; // middle
    case 2: return 2; // right
    case 3: return 8; // back
    case 4: return 16; // forward
    default: return 0;
  }
}

export function attachInput(canvas, send, gesture, isDialogOpen = () => false) {
  const bindings = [];
  const win = canvas.ownerDocument?.defaultView || globalThis;
  const listen = (target, name, handler, options) => {
    target.addEventListener(name, handler, options);
    bindings.push(() => target.removeEventListener(name, handler, options));
  };

  let logicalWidth = canvas.width || 1280;
  let logicalHeight = canvas.height || 720;
  const physical = new Map();
  const pointers = new Map();

  const heldButtons = () => {
    let mask = 0;
    for (const value of pointers.values()) mask |= value;
    return mask;
  };

  const point = event => {
    const r = canvas.getBoundingClientRect();
    const x = Math.floor((event.clientX - r.left) * logicalWidth / Math.max(r.width, 1));
    const y = Math.floor((event.clientY - r.top) * logicalHeight / Math.max(r.height, 1));
    return [x, y];
  };

  const updatePointer = (event, mask, cancel = false) => {
    const before = heldButtons();
    const pid = event.pointerId ?? 0;
    if (mask) pointers.set(pid, mask);
    else pointers.delete(pid);
    const after = heldButtons();
    if (!cancel) {
      send({pointer: point(event)});
    }
    for (let i = 0; i < MOUSE_BUTTON_CODES.length; i++) {
      const bit = 1 << i;
      if ((before ^ after) & bit) {
        const key = MOUSE_BUTTON_CODES[i];
        const down = Boolean(after & bit);
        send({
          key,
          down,
          pulse: down ? key : undefined,
          cancel: cancel ? key : undefined,
        });
      }
    }
  };

  listen(canvas, "contextmenu", event => event.preventDefault());

  listen(canvas, "pointermove", event => {
    if (isDialogOpen()) return;
    const pid = event.pointerId ?? 0;
    const mask = pointers.has(pid) ? (event.buttons || pointers.get(pid)) : 0;
    updatePointer(event, mask);
  });

  listen(canvas, "pointerdown", event => {
    if (isDialogOpen()) return;
    event.preventDefault();
    gesture();
    canvas.focus({preventScroll: true});
    if (event.isTrusted && typeof canvas.setPointerCapture === "function") {
      try {
        canvas.setPointerCapture(event.pointerId);
      } catch {}
    }
    const pid = event.pointerId ?? 0;
    const bit = buttonIndexToMaskBit(event.button);
    const prev = pointers.get(pid) ?? 0;
    const mask = (event.buttons | prev | bit);
    updatePointer(event, mask);
  });

  listen(canvas, "pointerup", event => {
    if (isDialogOpen()) return;
    const pid = event.pointerId ?? 0;
    const bit = buttonIndexToMaskBit(event.button);
    const prev = pointers.get(pid) ?? 0;
    const mask = event.buttons !== 0 ? (event.buttons & ~bit) : (prev & ~bit);
    updatePointer(event, mask);
  });

  listen(canvas, "pointercancel", event => {
    updatePointer(event, 0, true);
  });

  listen(canvas, "wheel", event => {
    if (isDialogOpen()) return;
    event.preventDefault();
    send({pointer: point(event), pulse: event.deltaY < 0 ? 4 : 5});
  }, {passive: false});

  listen(win, "keydown", event => {
    if (isDialogOpen() || event.isComposing || event.metaKey || !event.code) return;
    const key = KEY_CODES[event.code];
    if (!key) return;
    event.preventDefault();
    gesture();
    if (event.repeat || physical.has(event.code)) return;
    physical.set(event.code, key);
    send({key, down: true, pulse: key});
  });

  listen(win, "keyup", event => {
    const key = physical.get(event.code);
    physical.delete(event.code);
    if (key && ![...physical.values()].includes(key)) {
      send({key, down: false});
    }
  });

  const release = () => {
    for (let i = 0; i < MOUSE_BUTTON_CODES.length; i++) {
      if (heldButtons() & (1 << i)) {
        const key = MOUSE_BUTTON_CODES[i];
        send({key, down: false, cancel: key});
      }
    }
    for (const key of new Set(physical.values())) {
      send({key, down: false});
    }
    pointers.clear();
    physical.clear();
  };

  listen(win, "blur", () => {
    release();
    send({focused: false});
  });

  listen(win, "focus", () => {
    send({focused: true});
  });

  const dispose = () => {
    release();
    for (const remove of bindings) remove();
  };
  dispose.release = release;
  dispose.setSize = (width, height) => {
    if (Number.isFinite(width) && width > 0) logicalWidth = width;
    if (Number.isFinite(height) && height > 0) logicalHeight = height;
  };
  return dispose;
}
