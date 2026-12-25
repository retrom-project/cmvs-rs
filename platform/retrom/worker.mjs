// Worker thread for Retrom CMVS/CVNS runtime.
// Runs synchronous Content I/O (SharedArrayBuffer + Atomics.wait), WebGPU/WebGL2/CPU
// rendering directly to the transferred OffscreenCanvas, and AudioWorklet PCM pulling.
import init, {RetromCmvsEngine} from "../../build/retrom/pkg/cmvs_retrom.js";
import {SaveStore} from "./save-store.mjs";
import {CmvsVfs} from "./vfs.mjs";

const FRAME_INTERVAL_MS = 1000 / 60;
const MAX_SLICES_PER_TICK = 16;
const MAX_MS_PER_TICK = 10;

let wasm, engine, canvas, ctx2d, store, vfs, state, data, audioPort;
let usesGpu = false, gpuBackend = "cpu", gpuContextLost = false;
let lastWidth = 0, lastHeight = 0, lastPresentedSeq = -1;
let stopped = false, paused = false, frames = 0, timer = 0;
let lastFrameMs = 0, lastClockSec = -1, nextFrameDeadline = 0;
let activeCommentId = null;
let ticking = false;

// Single FIFO lock preventing wasm-bindgen `&mut self` aliasing across async engine calls
// (step_gpu / prepare_screenshot / enable_gpu), lifecycle commands, and AudioWorklet pulls.
let engineQueue = Promise.resolve();
let engineBorrowDepth = 0;
const pendingAudio = [];
const MAX_PENDING_AUDIO = 8;

function drainPendingAudio() {
  if (engineBorrowDepth > 0 || stopped || !engine || !audioPort) return;
  while (pendingAudio.length > 0 && !stopped && engine && engineBorrowDepth === 0) {
    const sampleFrames = pendingAudio.shift();
    try {
      const chunk = new Float32Array(sampleFrames * 2);
      engine.render_audio(chunk);
      audioPort.postMessage(chunk, [chunk.buffer]);
    } catch (error) {
      fail(error);
      return;
    }
  }
}

function withEngineLock(fn) {
  const task = engineQueue.then(async () => {
    engineBorrowDepth += 1;
    try {
      return await fn();
    } finally {
      engineBorrowDepth -= 1;
      drainPendingAudio();
    }
  });
  engineQueue = task.catch(() => {});
  return task;
}

const held = new Set();
const pulses = new Set();
const cancelled = new Set();
let pointer = [-1, -1];
let focused = true;

const post = (value, transfer = []) => globalThis.postMessage(value, transfer);
globalThis.cmvsNowMs = () => performance.now();
globalThis.cmvsYieldMs = ms => new Promise(resolve => setTimeout(resolve, ms));

function readFromHost(fileId, offset, length) {
  const out = new Uint8Array(length);
  for (let copied = 0; copied < length;) {
    if (Atomics.load(state, 0) === -2) throw new Error("CMVS_READ_ABORTED");
    const chunk = Math.min(length - copied, data.length);
    Atomics.store(state, 0, 1);
    post({type: "read", file: fileId, offset: offset + copied, length: chunk});
    while (Atomics.load(state, 0) === 1) {
      Atomics.wait(state, 0, 1);
    }
    if (Atomics.load(state, 0) !== 2 || Atomics.load(state, 1) !== chunk) {
      throw new Error("CMVS_READ_FAILED");
    }
    out.set(data.subarray(0, chunk), copied);
    copied += chunk;
  }
  return out;
}

function postSaveStatus(immediate = false) {
  if (!store) return;
  post({type: "status", ...store.status(Date.now(), immediate), frames});
}

function updateSaveClockIfNeeded() {
  const sec = Math.floor(Date.now() / 1000);
  if (sec === lastClockSec) return;
  lastClockSec = sec;
  const d = new Date(sec * 1000);
  engine.set_clock(new Uint16Array([
    d.getFullYear(),
    d.getMonth() + 1,
    d.getDate(),
    d.getHours(),
    d.getMinutes(),
    d.getSeconds(),
  ]));
}

function presentCpuFrame() {
  if (usesGpu || !ctx2d) return;
  const seq = Number(engine.frame_seq());
  if (seq === lastPresentedSeq) return;
  const width = engine.frame_width();
  const height = engine.frame_height();
  const ptr = engine.frame_ptr();
  const len = engine.frame_len();
  if (!ptr || !len || !width || !height) return;
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  const buffer = wasm.memory.buffer;
  const isShared = typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;
  const pixels = isShared
    ? new Uint8ClampedArray(buffer, ptr, len).slice()
    : new Uint8ClampedArray(buffer, ptr, len);
  ctx2d.putImageData(new ImageData(pixels, width, height), 0, 0);
  lastPresentedSeq = seq;
}

function pollCommentInput() {
  const req = engine.take_comment_input();
  if (!req) return;
  const id = req.id;
  const initial = req.initial;
  const maxChars = req.max_chars;
  req.free();
  if (id !== activeCommentId) {
    activeCommentId = id;
    post({
      type: "comment-input",
      dialog: {
        id,
        initial,
        maxChars,
        rect: Array.from(engine.comment_input_rect()),
      },
    });
  }
}

function scheduleNextFrame(immediate = false) {
  if (stopped || paused || gpuContextLost) return;
  clearTimeout(timer);
  const now = performance.now();
  if (immediate) {
    nextFrameDeadline = now;
    timer = setTimeout(() => void stepLoop(), 0);
    return;
  }
  if (nextFrameDeadline <= 0) {
    nextFrameDeadline = now + FRAME_INTERVAL_MS;
  } else {
    nextFrameDeadline += FRAME_INTERVAL_MS;
    if (nextFrameDeadline < now - FRAME_INTERVAL_MS) {
      nextFrameDeadline = now;
    }
  }
  const delay = Math.max(0, Math.round(nextFrameDeadline - now));
  timer = setTimeout(() => void stepLoop(), delay);
}

async function stepLoop() {
  if (stopped || paused || gpuContextLost || !engine || ticking) return;
  ticking = true;
  let result = 3;
  try {
    result = await withEngineLock(async () => {
      if (stopped || paused || gpuContextLost || !engine) return 3;
      const now = performance.now();
      const deltaMs = Math.max(0, Math.min(250, Math.round(now - lastFrameMs)));
      updateSaveClockIfNeeded();

      const keys = new Uint8Array([...held, ...pulses]);
      if (engine.needs_input()) {
        for (const code of cancelled) engine.cancel_code(code);
        cancelled.clear();
        pulses.clear();
      }

      const stepResult = usesGpu
        ? await engine.step_gpu(
          deltaMs,
          keys,
          pointer[0],
          pointer[1],
          focused,
          MAX_SLICES_PER_TICK,
          MAX_MS_PER_TICK,
        )
        : engine.step_cpu(
          deltaMs,
          keys,
          pointer[0],
          pointer[1],
          focused,
          MAX_SLICES_PER_TICK,
          MAX_MS_PER_TICK,
        );

      if (stopped || !engine) return 3;

      if (stepResult === 1) {
        lastFrameMs = now;
        presentCpuFrame();
        frames += 1;
        post({type: "status", ...store.status(Date.now(), false), frames});
      }
      pollCommentInput();

      if (stepResult === 2) {
        try {
          engine.save_preferences();
        } catch {}
        postSaveStatus(true);
        stopped = true;
        pendingAudio.length = 0;
        post({type: "exit"});
        engine.free();
        engine = null;
        return 2;
      }
      return stepResult;
    });
  } catch (error) {
    fail(error);
    return;
  } finally {
    ticking = false;
  }

  if (!stopped && !paused && !gpuContextLost) {
    if (result === 0) {
      scheduleNextFrame(true);
    } else if (result === 3) {
      nextFrameDeadline = performance.now() + 50;
      clearTimeout(timer);
      timer = setTimeout(() => void stepLoop(), 50);
    } else {
      scheduleNextFrame(false);
    }
  }
}

async function captureScreenshot() {
  if (!engine) return null;
  try {
    const ready = await engine.prepare_screenshot();
    if (ready) {
      const width = engine.screenshot_width();
      const height = engine.screenshot_height();
      const ptr = engine.screenshot_ptr();
      const len = engine.screenshot_len();
      if (ptr && len && width && height) {
        const pixels = new Uint8ClampedArray(wasm.memory.buffer, ptr, len).slice();
        return {kind: "rgba", width, height, buffer: pixels.buffer};
      }
    }
  } catch (error) {
    console.warn("[cmvs] GPU screenshot readback failed, falling back:", String(error));
  }
  if (canvas && typeof canvas.convertToBlob === "function") {
    try {
      return await canvas.convertToBlob({type: "image/png"});
    } catch {}
  }
  return null;
}

function fail(error) {
  stopped = true;
  clearTimeout(timer);
  post({type: "failure", error: String(error?.stack || error)});
}

const SOFTWARE_GL_RE = /swiftshader|llvmpipe|softpipe|subzero|software|basic render driver/i;

async function detectPreferredGpuBackend() {
  // Probe hardware GPU availability on a throwaway context BEFORE touching the target
  // OffscreenCanvas, because acquiring a failed WebGL/WebGPU context locks the canvas
  // against 2D fallback, and software-emulated WebGL (SwiftShader/llvmpipe) is far slower
  // for multi-layer bicubic shaders than the SIMD128 WASM CPU compositor.
  if (typeof navigator !== "undefined" && navigator.gpu && typeof navigator.gpu.requestAdapter === "function") {
    try {
      const adapter = await navigator.gpu.requestAdapter();
      if (adapter && !adapter.isFallbackAdapter) return "webgpu";
    } catch {}
  }
  if (typeof OffscreenCanvas === "function") {
    try {
      const probe = new OffscreenCanvas(1, 1);
      const gl = probe.getContext("webgl2", {failIfMajorPerformanceCaveat: true});
      if (gl) {
        const dbg = gl.getExtension("WEBGL_debug_renderer_info");
        const renderer = dbg
          ? String(gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL) || "")
          : String(gl.getParameter(gl.RENDERER) || "");
        gl.getExtension("WEBGL_lose_context")?.loseContext();
        if (!SOFTWARE_GL_RE.test(renderer)) {
          return "webgl2";
        }
      }
    } catch {}
  }
  return "cpu";
}

async function initializeRendering(targetCanvas) {
  const preferred = await detectPreferredGpuBackend();
  let gpuError = null;
  if (preferred !== "cpu") {
    try {
      await engine.enable_gpu(targetCanvas, preferred);
      usesGpu = true;
      gpuBackend = engine.gpu_backend();
      return;
    } catch (error) {
      gpuError = String(error?.stack || error);
      console.warn(`[cmvs] GPU backend '${preferred}' init failed:`, gpuError);
    }
  }

  // Fast SIMD128 WASM CPU compositor directly onto the transferred OffscreenCanvas
  // (zero main-thread pixel copies, instant screenshots, zero WebGL warnings).
  usesGpu = false;
  gpuBackend = "cpu";
  targetCanvas.width = lastWidth;
  targetCanvas.height = lastHeight;
  ctx2d = targetCanvas.getContext("2d", {alpha: false});
  if (!ctx2d) {
    throw new Error(`CMVS_RENDER_CONTEXT_UNAVAILABLE (${preferred}: ${gpuError})`);
  }
}

async function start(message) {
  state = new Int32Array(message.shared, 0, 4);
  data = new Uint8Array(message.shared, 16);
  wasm = await init({module_or_path: message.wasmURL});
  store = new SaveStore(message.identity, message.restore);
  vfs = new CmvsVfs(message.files, store, readFromHost, {
    onSaveChange: () => postSaveStatus(false),
  });
  globalThis.cmvsFs = vfs;
  canvas = message.canvas;

  engine = new RetromCmvsEngine(
    new Uint8Array(message.font),
    message.engineProfile || "auto",
    message.textEncoding || "auto",
    message.sampleRate || 48000,
    undefined,
    undefined,
    undefined,
    message.textHook ? new Uint8Array(message.textHook) : undefined,
  );
  engine.set_random_seed(Date.now() >>> 0);
  updateSaveClockIfNeeded();

  lastWidth = engine.width();
  lastHeight = engine.height();

  await initializeRendering(canvas);

  if (usesGpu && gpuBackend === "webgl2" && typeof canvas?.addEventListener === "function") {
    canvas.addEventListener("webglcontextlost", event => {
      event.preventDefault();
      if (stopped || !engine) return;
      gpuContextLost = true;
      clearTimeout(timer);
    });
    canvas.addEventListener("webglcontextrestored", () => {
      if (stopped || !engine) return;
      void withEngineLock(async () => {
        if (stopped || !engine) return;
        try {
          engine.disable_gpu();
          await engine.enable_gpu(canvas, "webgl2");
          gpuContextLost = false;
          if (!paused) {
            nextFrameDeadline = performance.now();
            scheduleNextFrame(true);
          }
        } catch (error) {
          fail(error);
        }
      });
    });
  }

  post({type: "size", width: lastWidth, height: lastHeight});

  if (message.audioPort) {
    audioPort = message.audioPort;
    audioPort.onmessage = event => {
      if (stopped || !engine) return;
      if (engineBorrowDepth > 0) {
        if (pendingAudio.length < MAX_PENDING_AUDIO) {
          pendingAudio.push(event.data);
        }
        return;
      }
      try {
        const chunk = new Float32Array(event.data * 2);
        engine.render_audio(chunk);
        audioPort.postMessage(chunk, [chunk.buffer]);
      } catch (error) {
        fail(error);
      }
    };
  }

  lastFrameMs = performance.now();
  // Step until the first frame is ready (bounded) so startup delivers a painted frame.
  for (let i = 0; i < 64 && !stopped; i++) {
    const keys = new Uint8Array(0);
    const res = usesGpu
      ? await engine.step_gpu(0, keys, -1, -1, true, MAX_SLICES_PER_TICK, MAX_MS_PER_TICK)
      : engine.step_cpu(0, keys, -1, -1, true, MAX_SLICES_PER_TICK, MAX_MS_PER_TICK);
    if (res === 1) {
      presentCpuFrame();
      frames += 1;
      break;
    }
    if (res === 2) {
      try {engine.save_preferences();} catch {}
      stopped = true;
      post({
        type: "started",
        ...store.status(Date.now(), true),
        frames,
        backend: gpuBackend,
        profileId: engine.profile_id(),
        encoding: engine.encoding_name(),
      });
      post({type: "exit"});
      engine.free();
      engine = null;
      return;
    }
    if (res === 3) break;
  }

  post({
    type: "started",
    ...store.status(Date.now(), false),
    frames,
    backend: gpuBackend,
    profileId: engine.profile_id(),
    encoding: engine.encoding_name(),
  });

  if (!stopped) {
    nextFrameDeadline = performance.now();
    scheduleNextFrame(false);
  }
}

function applyInput(input) {
  if (stopped) return;
  if (input.key !== undefined) {
    if (input.down) held.add(input.key);
    else held.delete(input.key);
  }
  if (input.pulse !== undefined) {
    pulses.add(input.pulse);
  }
  if (input.cancel !== undefined) {
    held.delete(input.cancel);
    pulses.delete(input.cancel);
    cancelled.add(input.cancel);
  }
  if (Array.isArray(input.pointer)) {
    pointer = input.pointer;
  }
  if (input.focused !== undefined) {
    focused = Boolean(input.focused);
    if (!focused) {
      held.clear();
      pulses.clear();
      pointer = [-1, -1];
    }
  }
}

// Input updates remain live without blocking on an async GPU frame; lifecycle commands
// serialize through the same engine lock as stepLoop to prevent wasm-bindgen aliasing.
globalThis.onmessage = event => {
  const message = event.data;
  if (message.type === "input") {
    applyInput(message.input);
    return;
  }
  void withEngineLock(async () => {
    try {
      if (message.type === "start") {
        await start(message);
        return;
      }
      let value;
      switch (message.type) {
        case "pause":
          paused = true;
          clearTimeout(timer);
          if (engine) {
            engine.set_paused(true);
            try {engine.save_preferences();} catch {}
          }
          postSaveStatus(true);
          break;
        case "resume":
          if (!stopped && paused) {
            paused = false;
            engine?.set_paused(false);
            lastFrameMs = performance.now();
            if (!gpuContextLost) {
              nextFrameDeadline = performance.now();
              scheduleNextFrame(false);
            }
          }
          break;
        case "export":
          if (engine) {
            try {engine.save_preferences();} catch {}
          }
          value = store.export();
          break;
        case "acknowledge":
          store.acknowledge(message.revision);
          postSaveStatus(false);
          break;
        case "screenshot":
          value = await captureScreenshot();
          break;
        case "comment-input":
          activeCommentId = null;
          engine?.submit_comment_input(message.dialogId, message.text ?? undefined);
          break;
        case "resize":
          engine?.resize_output(message.width, message.height);
          break;
        case "close":
          stopped = true;
          clearTimeout(timer);
          pendingAudio.length = 0;
          if (engine) {
            try {engine.save_preferences();} catch {}
            engine.release_all_inputs();
            engine.free();
            engine = null;
          }
          break;
        default:
          throw new Error("CMVS_COMMAND_INVALID");
      }
      if (message.id) {
        const transfer = value && value.kind === "rgba" && value.buffer instanceof ArrayBuffer
          ? [value.buffer]
          : [];
        post({type: "result", id: message.id, value}, transfer);
      }
    } catch (error) {
      if (message.id) post({type: "result", id: message.id, error: String(error)});
      else fail(error);
    }
  });
};
