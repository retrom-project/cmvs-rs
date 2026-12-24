import test from "node:test";
import assert from "node:assert/strict";
import vm from "node:vm";
import {create, normalizeTextHook} from "./bridge.mjs";

function installHostEnv() {
  const saved = {
    crossOriginIsolated: Object.getOwnPropertyDescriptor(globalThis, "crossOriginIsolated"),
    Worker: globalThis.Worker,
    AudioContext: globalThis.AudioContext,
    AudioWorkletNode: globalThis.AudioWorkletNode,
    fetch: globalThis.fetch,
  };

  const workers = [];
  const posted = [];

  Object.defineProperty(globalThis, "crossOriginIsolated", {
    value: true,
    configurable: true,
    writable: true,
  });

  globalThis.fetch = async () => ({
    ok: true,
    arrayBuffer: async () => new Uint8Array([0x00, 0x01, 0x00, 0x00]).buffer,
  });

  globalThis.AudioContext = class FakeAudioContext {
    constructor() {
      this.sampleRate = 48000;
      this.destination = {};
      this.audioWorklet = {addModule: async () => {}};
    }
    createGain() {
      return {gain: {value: 1}, connect() {}, disconnect() {}};
    }
    async resume() {}
    async suspend() {}
    async close() {}
  };

  globalThis.AudioWorkletNode = class FakeAudioWorkletNode {
    constructor() {
      this.port = {postMessage() {}};
    }
    connect() {}
    disconnect() {}
  };

  globalThis.Worker = class FakeWorker {
    constructor(url, opts) {
      this.url = url;
      this.opts = opts;
      this.onmessage = null;
      this.onerror = null;
      this.terminated = false;
      workers.push(this);
    }
    postMessage(message, transfer = []) {
      posted.push({message, transfer});
      if (message.type === "start") {
        queueMicrotask(() => {
          this.onmessage?.({
            data: {type: "started", frames: 1, progress: false, revision: "0", changed: false},
          });
        });
      }
    }
    terminate() {
      this.terminated = true;
    }
  };

  const fakeWin = {
    addEventListener() {},
    removeEventListener() {},
  };

  const makeCanvas = () => ({
    width: 1280,
    height: 720,
    style: {},
    ownerDocument: {defaultView: fakeWin},
    addEventListener() {},
    removeEventListener() {},
    focus() {},
    getBoundingClientRect: () => ({left: 0, top: 0, width: 1280, height: 720}),
    transferControlToOffscreen: () => ({kind: "offscreen"}),
  });

  const makeOptions = (extra = {}) => ({
    canvas: makeCanvas(),
    files: [],
    readFile: async () => new Uint8Array(0),
    workerURL: "blob:worker",
    wasmURL: "blob:wasm",
    fontURL: "blob:font",
    audioWorkletURL: "blob:worklet",
    identity: "test-game",
    onFailure: err => {
      throw err;
    },
    onExit: () => {},
    ...extra,
  });

  const restore = () => {
    if (saved.crossOriginIsolated) {
      Object.defineProperty(globalThis, "crossOriginIsolated", saved.crossOriginIsolated);
    } else {
      delete globalThis.crossOriginIsolated;
    }
    globalThis.Worker = saved.Worker;
    globalThis.AudioContext = saved.AudioContext;
    globalThis.AudioWorkletNode = saved.AudioWorkletNode;
    globalThis.fetch = saved.fetch;
  };

  return {workers, posted, makeOptions, restore};
}

test("normalizeTextHook handles null, empty, views, ArrayBuffer, and cross-realm buffers without neutering caller", () => {
  assert.equal(normalizeTextHook(undefined), null);
  assert.equal(normalizeTextHook(null), null);
  assert.equal(normalizeTextHook(new Uint8Array(0)), null);
  assert.equal(normalizeTextHook(new ArrayBuffer(0)), null);

  // Subarray with non-zero byteOffset copies only the sliced range and leaves caller intact.
  const backing = new Uint8Array([9, 1, 2, 3, 4, 9]);
  const view = backing.subarray(1, 5);
  const clonedView = normalizeTextHook(view);
  assert.ok(clonedView instanceof ArrayBuffer);
  assert.notEqual(clonedView, backing.buffer);
  assert.deepEqual(Array.from(new Uint8Array(clonedView)), [1, 2, 3, 4]);
  assert.equal(backing.buffer.byteLength, 6);

  // Plain ArrayBuffer is cloned into a distinct ArrayBuffer.
  const ab = new Uint8Array([0x52, 0x54, 0x58, 0x54]).buffer;
  const clonedAb = normalizeTextHook(ab);
  assert.ok(clonedAb instanceof ArrayBuffer);
  assert.notEqual(clonedAb, ab);
  assert.deepEqual(Array.from(new Uint8Array(clonedAb)), [0x52, 0x54, 0x58, 0x54]);
  assert.equal(ab.byteLength, 4);

  // Cross-realm Uint8Array and ArrayBuffer from vm.runInNewContext.
  const foreignU8 = vm.runInNewContext("new Uint8Array([10, 20, 30, 40]).subarray(1, 3)");
  const foreignAb = vm.runInNewContext("new Uint8Array([50, 60, 70]).buffer");
  const foreignEmptyAb = vm.runInNewContext("new ArrayBuffer(0)");
  assert.equal(foreignU8 instanceof Uint8Array, false);
  assert.equal(foreignAb instanceof ArrayBuffer, false);

  const normU8 = normalizeTextHook(foreignU8);
  assert.ok(normU8 instanceof ArrayBuffer);
  assert.deepEqual(Array.from(new Uint8Array(normU8)), [20, 30]);

  const normAb = normalizeTextHook(foreignAb);
  assert.ok(normAb instanceof ArrayBuffer);
  assert.deepEqual(Array.from(new Uint8Array(normAb)), [50, 60, 70]);

  assert.equal(normalizeTextHook(foreignEmptyAb), null);

  for (const invalid of ["bad", 42, {}, [], true]) {
    assert.throws(() => normalizeTextHook(invalid), /CMVS_TEXT_HOOK_INVALID/);
  }
});

test("bridge forwards and transfers normalized textHook (including cross-realm) and rejects invalid types before Worker spawn", async () => {
  const env = installHostEnv();
  try {
    // 1. Null / omitted / empty textHook -> posts null and does not include null in transfer list.
    for (const raw of [undefined, null, new Uint8Array(0), new ArrayBuffer(0)]) {
      env.posted.length = 0;
      const session = await create(env.makeOptions({textHook: raw}));
      assert.equal(env.posted.length, 1);
      assert.equal(env.posted[0].message.type, "start");
      assert.equal(env.posted[0].message.textHook, null);
      assert.equal(env.posted[0].transfer.length, 3);
      assert.ok(!env.posted[0].transfer.includes(null));
      await session.close();
    }

    // 2. Same-realm Uint8Array -> cloned, transferred, caller buffer not neutered.
    env.posted.length = 0;
    const callerU8 = new Uint8Array([0x52, 0x54, 0x58, 0x54, 0x54, 0x48, 0x4b, 0x31]);
    const sU8 = await create(env.makeOptions({textHook: callerU8}));
    assert.equal(env.posted.length, 1);
    const sentU8 = env.posted[0].message.textHook;
    assert.ok(sentU8 instanceof ArrayBuffer);
    assert.notEqual(sentU8, callerU8.buffer);
    assert.ok(env.posted[0].transfer.includes(sentU8));
    assert.deepEqual(Array.from(new Uint8Array(sentU8)), Array.from(callerU8));
    assert.equal(callerU8.byteLength, 8);
    await sU8.close();

    // 3. Same-realm ArrayBuffer -> cloned and transferred.
    env.posted.length = 0;
    const callerAb = new Uint8Array([1, 2, 3, 4]).buffer;
    const sAb = await create(env.makeOptions({textHook: callerAb}));
    const sentAb = env.posted[0].message.textHook;
    assert.ok(sentAb instanceof ArrayBuffer);
    assert.notEqual(sentAb, callerAb);
    assert.ok(env.posted[0].transfer.includes(sentAb));
    assert.deepEqual(Array.from(new Uint8Array(sentAb)), [1, 2, 3, 4]);
    await sAb.close();

    // 4. Cross-realm Uint8Array & ArrayBuffer via vm.runInNewContext.
    for (const expr of [
      "new Uint8Array([7, 8, 9])",
      "new Uint8Array([7, 8, 9]).buffer",
    ]) {
      env.posted.length = 0;
      const foreign = vm.runInNewContext(expr);
      const sForeign = await create(env.makeOptions({textHook: foreign}));
      const sent = env.posted[0].message.textHook;
      assert.ok(sent instanceof ArrayBuffer);
      assert.ok(env.posted[0].transfer.includes(sent));
      assert.deepEqual(Array.from(new Uint8Array(sent)), [7, 8, 9]);
      await sForeign.close();
    }

    // 5. Invalid textHook type MUST reject with CMVS_TEXT_HOOK_INVALID BEFORE spawning Worker.
    const workersBefore = env.workers.length;
    for (const invalid of ["not-bytes", 123, {bytes: [1, 2]}, [1, 2, 3]]) {
      await assert.rejects(
        () => create(env.makeOptions({textHook: invalid})),
        /CMVS_TEXT_HOOK_INVALID/,
      );
      assert.equal(env.workers.length, workersBefore, "Worker must not spawn on invalid textHook");
    }
  } finally {
    env.restore();
  }
});
