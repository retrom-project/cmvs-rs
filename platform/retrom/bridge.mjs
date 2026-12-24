// Retrom host bridge for CMVS/CVNS. All game bytes arrive through the host's bounded Content I/O reader.
import {attachInput} from "./input.mjs";
import {openAudio} from "./audio.mjs";
import {createDialogController} from "./dialogs.mjs";

export const abi = "cmvs-host-v1";

export function normalizeTextHook(raw) {
  if (raw == null) return null;
  if (ArrayBuffer.isView(raw)) {
    if (raw.byteLength === 0) return null;
    return new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength).slice().buffer;
  }
  if (raw instanceof ArrayBuffer || Object.prototype.toString.call(raw) === "[object ArrayBuffer]") {
    if (raw.byteLength === 0) return null;
    return new Uint8Array(raw).slice().buffer;
  }
  throw new Error("CMVS_TEXT_HOOK_INVALID");
}

export async function create(options) {
  const {canvas, files, readFile, onFailure, onExit} = options;
  if (!globalThis.crossOriginIsolated || typeof SharedArrayBuffer !== "function") {
    throw new Error("CMVS_ISOLATION_REQUIRED");
  }
  const textHook = normalizeTextHook(options.textHook);
  const shared = new SharedArrayBuffer(16 + 4 * 1024 * 1024);
  const state = new Int32Array(shared, 0, 4);
  const data = new Uint8Array(shared, 16);

  let worker, audio, disposeInput, dialogs, closing;
  let stopped = false, readyState = false, nextId = 0, frames = 0;
  let status = {progress: false, revision: "0", changed: false};
  const pending = new Map();

  const command = (type, values = {}) => new Promise((resolve, reject) => {
    if (stopped) {
      reject(new Error("CMVS_STOPPED"));
      return;
    }
    const id = ++nextId;
    pending.set(id, {resolve, reject});
    worker.postMessage({type, id, ...values});
  });

  const notify = (type, values = {}) => {
    if (!stopped && (type !== "input" || readyState)) {
      worker.postMessage({type, ...values});
    }
  };

  const close = () => closing ??= (async () => {
    stopped = true;
    dialogs?.close();
    disposeInput?.();
    Atomics.store(state, 0, -2);
    Atomics.notify(state, 0);
    worker?.terminate();
    for (const {reject} of pending.values()) reject(new Error("CMVS_STOPPED"));
    pending.clear();
    await audio?.close();
  })();

  const failure = error => {
    if (!stopped) {
      onFailure(error);
      void close().catch(onFailure);
    }
  };

  try {
    worker = new Worker(options.workerURL, {type: "module", name: "Retrom CMVS"});
    worker.onerror = event => failure(new Error(event.message || "CMVS_WORKER_ERROR"));

    dialogs = createDialogController(canvas, (dialogId, text) => {
      notify("comment-input", {dialogId, text});
    });

    const ready = new Promise((resolve, reject) => {
      pending.set(0, {resolve, reject});
      worker.onmessage = async event => {
        const message = event.data;
        if (stopped) return;
        if (message.type === "size") {
          canvas.style.aspectRatio = `${message.width} / ${message.height}`;
          disposeInput?.setSize(message.width, message.height);
        } else if (message.type === "read") {
          try {
            const file = files[message.file];
            if (!file || !Number.isSafeInteger(message.offset) || message.offset < 0 ||
                !Number.isSafeInteger(message.length) || message.length < 1 || message.length > data.length ||
                message.offset + message.length > file.sizeBytes) {
              throw new Error("CMVS_READ_INVALID");
            }
            const bytes = await readFile(file.path, message.offset, message.length);
            if (stopped || Atomics.load(state, 0) !== 1) return;
            if (bytes.length !== message.length) throw new Error("CMVS_READ_LENGTH_MISMATCH");
            data.set(bytes);
            Atomics.store(state, 1, bytes.length);
            Atomics.store(state, 0, 2);
            Atomics.notify(state, 0);
          } catch (error) {
            Atomics.store(state, 0, -1);
            Atomics.notify(state, 0);
            failure(error);
          }
        } else if (message.type === "started" || message.type === "status") {
          frames = message.frames;
          status = {progress: message.progress, revision: message.revision, changed: message.changed};
          if (message.type === "started") {
            pending.get(0)?.resolve();
            pending.delete(0);
          }
        } else if (message.type === "result") {
          const call = pending.get(message.id);
          pending.delete(message.id);
          if (message.error) call?.reject(new Error(message.error));
          else call?.resolve(message.value);
        } else if (message.type === "failure") {
          failure(new Error(message.error));
        } else if (message.type === "exit") {
          onExit?.();
        } else if (message.type === "comment-input") {
          disposeInput?.release();
          dialogs.openCommentDialog(message.dialog);
        }
      };
    });
    void ready.catch(() => {});

    const font = await fetch(options.fontURL).then(response => {
      if (!response.ok) throw new Error("CMVS_FONT_LOAD_FAILED");
      return response.arrayBuffer();
    });
    audio = await openAudio(options.audioWorkletURL);
    disposeInput = attachInput(
      canvas,
      input => notify("input", {input}),
      () => audio.resume().catch(failure),
      () => dialogs.isOpen(),
    );
    const offscreen = canvas.transferControlToOffscreen();
    const transfer = [offscreen, font, audio.port];
    if (textHook) transfer.push(textHook);
    worker.postMessage({
      type: "start",
      files,
      canvas: offscreen,
      shared,
      wasmURL: options.wasmURL,
      identity: options.identity,
      restore: options.restore,
      engineProfile: options.engineProfile || "auto",
      textEncoding: options.textEncoding || "auto",
      font,
      textHook,
      sampleRate: audio.sampleRate,
      audioPort: audio.port,
    }, transfer);

    await ready;
    readyState = true;
    return {
      frames: () => frames,
      status: () => status,
      export: () => command("export"),
      acknowledge: revision => notify("acknowledge", {revision}),
      screenshot: async () => {
        const result = await command("screenshot");
        if (result && result.kind === "rgba") {
          const imageData = new ImageData(
            new Uint8ClampedArray(result.buffer),
            result.width,
            result.height,
          );
          if (typeof OffscreenCanvas === "function") {
            const off = new OffscreenCanvas(result.width, result.height);
            const offCtx = off.getContext("2d", {alpha: false});
            if (offCtx) {
              offCtx.putImageData(imageData, 0, 0);
              const blob = await off.convertToBlob({type: "image/png"});
              if (blob?.size) return blob;
            }
          }
          const doc = canvas.ownerDocument || document;
          const scratch = doc.createElement("canvas");
          scratch.width = result.width;
          scratch.height = result.height;
          const scratchCtx = scratch.getContext("2d", {alpha: false});
          if (!scratchCtx) throw new Error("CMVS_SCREENSHOT_UNAVAILABLE");
          scratchCtx.putImageData(imageData, 0, 0);
          return await new Promise((resolve, reject) =>
            scratch.toBlob(
              blob => (blob?.size ? resolve(blob) : reject(new Error("CMVS_SCREENSHOT_UNAVAILABLE"))),
              "image/png",
            ),
          );
        }
        return result;
      },
      pause: async () => {
        disposeInput.release();
        await command("pause");
        await audio.pause();
      },
      resume: async () => {
        await command("resume");
        await audio.resume();
      },
      volume: value => audio.volume(value),
      close,
    };
  } catch (error) {
    await close();
    throw error;
  }
}

globalThis.retromCmvs = Object.freeze({abi, create});
