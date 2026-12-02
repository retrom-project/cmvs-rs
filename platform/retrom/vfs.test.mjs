import test from "node:test";
import assert from "node:assert/strict";
import {SaveStore} from "./save-store.mjs";
import {CmvsVfs} from "./vfs.mjs";

test("serves bounded block-cached reads from game content and isolates writable /user overlay", () => {
  const payload = new Uint8Array(200 * 1024);
  for (let i = 0; i < payload.length; i++) payload[i] = (i * 31) & 0xff;

  const calls = [];
  const readRange = (fileId, offset, length) => {
    calls.push({fileId, offset, length});
    return payload.slice(offset, offset + length);
  };

  const store = new SaveStore("d".repeat(64));
  let saveNotifications = 0;
  const vfs = new CmvsVfs(
    [{path: "Data/Pack/Script.cpz", sizeBytes: payload.length}],
    store,
    readRange,
    {blockSize: 64 * 1024, maxCacheBytes: 128 * 1024, onSaveChange: () => { saveNotifications += 1; }},
  );

  // Case-insensitive lookup and directory detection.
  assert.equal(vfs.size("/game/data/pack/script.cpz"), payload.length);
  assert.equal(vfs.size("/game/DATA/PACK"), -2);
  assert.equal(vfs.size("/game/missing.cpz"), -1);

  // Two small reads in the same 64 KiB block hit host Content I/O only once.
  const first = vfs.read("/game/data/pack/script.cpz", 16, 32);
  const second = vfs.read("/game/data/pack/script.cpz", 1024, 64);
  assert.deepEqual(first, payload.slice(16, 48));
  assert.deepEqual(second, payload.slice(1024, 1088));
  assert.equal(calls.length, 1);
  assert.equal(calls[0].length, 64 * 1024);

  // Game data is strictly read-only.
  assert.throws(() => vfs.operation("truncate", "/game/data/pack/script.cpz", ""), /CMVS_GAME_DATA_READ_ONLY/);

  // /user writes and atomic renames update SaveStore cleanly.
  const saveBytes = new Uint8Array(128);
  saveBytes.set([0x43, 0x53, 0x56, 0x32]); // CSV2
  vfs.operation("mkdir", "/user", "");
  vfs.operation("truncate", "/user/save001.dat.tmp", "");
  vfs.write("/user/save001.dat.tmp", 0, saveBytes);
  assert.equal(saveNotifications, 0);
  vfs.operation("rename", "/user/save001.dat.tmp", "/user/save001.dat");
  assert.equal(saveNotifications, 1);
  assert.deepEqual(vfs.read("/user/save001.dat", 0, 128), saveBytes);
});
