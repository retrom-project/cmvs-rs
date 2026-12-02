import test from "node:test";
import assert from "node:assert/strict";
import {SaveStore, isProgressSave} from "./save-store.mjs";

function makeHeaderedBytes(magic, length = 128) {
  const bytes = new Uint8Array(length);
  for (let i = 0; i < magic.length; i++) bytes[i] = magic.charCodeAt(i);
  for (let i = magic.length; i < length; i++) bytes[i] = i & 0xff;
  return bytes;
}

test("distinguishes CMVS CSV2 save000.dat and CVNS CSP1 saves from CVNS CSS0 system save", () => {
  assert.equal(isProgressSave("save000.dat", makeHeaderedBytes("CSV2")), true);
  assert.equal(isProgressSave("save900.dat", makeHeaderedBytes("CSV2")), true);
  assert.equal(isProgressSave("save001.dat", makeHeaderedBytes("CSP1")), true);
  assert.equal(isProgressSave("save000.dat", makeHeaderedBytes("CSS0")), false);
  assert.equal(isProgressSave("system.dat", makeHeaderedBytes("CSS1")), false);
  assert.equal(isProgressSave("save000.dat", makeHeaderedBytes("CSV2", 32)), false);
});

test("tracks atomic .tmp -> rename saves, quick saves, acknowledge, and roundtrip restore", () => {
  const scope = "a".repeat(64);
  const store = new SaveStore(scope);
  assert.equal(store.status().progress, false);
  assert.equal(store.status().changed, false);

  // System save alone is not gameplay progress.
  store.truncate("system.dat.tmp");
  store.writeAt("system.dat.tmp", 0, makeHeaderedBytes("CSS1"));
  assert.equal(store.status().revision, "0");
  store.rename("system.dat.tmp", "system.dat");
  assert.equal(store.status().progress, false);
  assert.notEqual(store.status().revision, "0");
  assert.throws(() => store.export(), /CMVS_NO_SAVE/);

  // Standard gameplay save via atomic temp + rename immediately marks progress & changed.
  const slot1 = makeHeaderedBytes("CSV2", 256);
  store.truncate("save001.dat.tmp");
  store.writeAt("save001.dat.tmp", 0, slot1);
  store.rename("save001.dat.tmp", "save001.dat");
  const status1 = store.status();
  assert.equal(status1.progress, true);
  assert.equal(status1.changed, true);

  const exported1 = store.export();
  assert.equal(exported1.snapshot.format, "cmvs-save-files");
  assert.equal(exported1.snapshot.files.length, 2);
  store.acknowledge(exported1.revision);
  assert.equal(store.status().changed, false);

  // Quick save slot (e.g. save900.dat) triggers another immediate save point.
  const qsave = makeHeaderedBytes("CSV2", 300);
  store.truncate("save900.dat");
  store.writeAt("save900.dat", 0, qsave);
  assert.equal(store.status().changed, true);

  const exported2 = store.export();
  const restored = new SaveStore(scope, exported2.snapshot);
  assert.deepEqual(restored.get("save001.dat"), slot1);
  assert.deepEqual(restored.get("save900.dat"), qsave);
  assert.equal(restored.status().progress, true);
});

test("rejects mismatched scope or corrupted snapshot payloads", () => {
  const scope = "b".repeat(64);
  assert.throws(
    () => new SaveStore(scope, {format: "cmvs-save-files", version: 1, scope: "c".repeat(64), files: []}),
    /CMVS_SAVE_INVALID/,
  );
  assert.throws(
    () => new SaveStore(scope, {format: "cmvs-save-files", version: 1, scope, files: [{path: "../bad", data: ""}]}),
    /CMVS_SAVE_PATH_INVALID/,
  );
});
