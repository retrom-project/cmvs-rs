// Retrom CMVS/CVNS save store. Host owns persistence and user isolation.
export const maximum = 128 * 1024 * 1024;
export const decodedMaximum = 64 * 1024 * 1024;
export const systemSyncDelayMs = 30_000;

export function savePath(path) {
  if (typeof path !== "string" || !path || path.length > 4096 || /[\\:\x00-\x1f]/.test(path) ||
      path.split("/").some(part => !part || part === "." || part === "..")) {
    throw new Error("CMVS_SAVE_PATH_INVALID");
  }
  return path.toLowerCase();
}

export function isTransientPath(path) {
  return path.endsWith(".lock") || path.endsWith(".tmp");
}

/**
 * Returns true only for actual gameplay save slots (standard or quick saves):
 * - CMVS: `saveNNN.dat` with `CSV2`..`CSV9` header.
 * - CVNS: `saveNNN.dat` with `CSP1`..`CSP9` header (excludes CVNS `save000.dat` `CSS0` system save).
 */
export function isProgressSave(path, bytes) {
  if (!/(?:^|\/)save\d{3,}\.dat$/u.test(path)) return false;
  if (!(bytes instanceof Uint8Array) || bytes.length < 64) return false;
  const b0 = bytes[0], b1 = bytes[1], b2 = bytes[2], b3 = bytes[3];
  if (b0 === 0x43 && b1 === 0x53 && b2 === 0x56 && b3 >= 0x32 && b3 <= 0x39) return true; // CSV2..CSV9
  if (b0 === 0x43 && b1 === 0x53 && b2 === 0x50 && b3 >= 0x31 && b3 <= 0x39) return true; // CSP1..CSP9
  return false;
}

function base64(bytes) {
  let value = "";
  for (let offset = 0; offset < bytes.length; offset += 8192) {
    value += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
  }
  return btoa(value);
}

export class SaveStore {
  constructor(scope, snapshot = null) {
    this.scope = scope;
    this.files = new Map();
    this.transient = new Map();
    this.encoded = new Map();
    this.revision = 0;
    this.acknowledged = 0;
    this.savePoint = 0;
    this.acknowledgedSavePoint = 0;
    this.capturedSavePoint = 0;
    this.changedAt = 0;
    if (!snapshot) return;
    if (snapshot.format !== "cmvs-save-files" || snapshot.version !== 1 || snapshot.scope !== scope ||
        !Array.isArray(snapshot.files) || JSON.stringify(snapshot).length > maximum) {
      throw new Error("CMVS_SAVE_INVALID");
    }
    for (const entry of snapshot.files) {
      const path = savePath(entry.path);
      if (isTransientPath(path) || this.files.has(path) || typeof entry.data !== "string") {
        throw new Error("CMVS_SAVE_INVALID");
      }
      const bytes = Uint8Array.from(atob(entry.data), char => char.charCodeAt(0));
      if (base64(bytes) !== entry.data) {
        throw new Error("CMVS_SAVE_INVALID");
      }
      this.files.set(path, bytes);
      this.encoded.set(path, entry.data);
    }
    this.check();
  }

  check() {
    let bytes = 0;
    for (const data of this.files.values()) bytes += data.length;
    if (this.files.size > 10000 || bytes > decodedMaximum) {
      throw new Error("CMVS_SAVE_LIMIT");
    }
  }

  has(path) {
    const normalized = savePath(path);
    return isTransientPath(normalized) ? this.transient.has(normalized) : this.files.has(normalized);
  }

  get(path) {
    const normalized = savePath(path);
    return isTransientPath(normalized) ? this.transient.get(normalized) : this.files.get(normalized);
  }

  truncate(path) {
    const normalized = savePath(path);
    if (isTransientPath(normalized)) {
      this.transient.set(normalized, new Uint8Array());
      return false;
    }
    return this.write(normalized, new Uint8Array());
  }

  writeAt(path, offset, bytes) {
    const normalized = savePath(path);
    if (!Number.isSafeInteger(offset) || offset < 0) {
      throw new Error("CMVS_SAVE_OFFSET_INVALID");
    }
    const existing = this.get(normalized);
    if (!existing) {
      throw new Error("CMVS_SAVE_FILE_NOT_OPEN");
    }
    const end = offset + bytes.length;
    if (end > decodedMaximum) {
      throw new Error("CMVS_SAVE_LIMIT");
    }
    const next = new Uint8Array(Math.max(existing.length, end));
    next.set(existing);
    next.set(bytes, offset);
    if (isTransientPath(normalized)) {
      this.transient.set(normalized, next);
      return false;
    }
    return this.write(normalized, next);
  }

  write(path, bytes) {
    const normalized = savePath(path);
    const copy = bytes.slice();
    if (isTransientPath(normalized)) {
      this.transient.set(normalized, copy);
      return false;
    }
    const previous = this.files.get(normalized);
    if (previous?.length === copy.length && previous.every((byte, index) => byte === copy[index])) {
      return false;
    }
    this.files.set(normalized, copy);
    try {
      this.check();
    } catch (error) {
      if (previous) this.files.set(normalized, previous);
      else this.files.delete(normalized);
      throw error;
    }
    this.encoded.delete(normalized);
    this.revision += 1;
    if (!this.changedAt) {
      this.changedAt = Date.now();
    }
    if (isProgressSave(normalized, copy)) {
      this.savePoint += 1;
    }
    return true;
  }

  remove(path) {
    const normalized = savePath(path);
    if (isTransientPath(normalized)) {
      return this.transient.delete(normalized);
    }
    if (this.files.delete(normalized)) {
      this.encoded.delete(normalized);
      this.revision += 1;
      if (!this.changedAt) {
        this.changedAt = Date.now();
      }
      return true;
    }
    return false;
  }

  rename(from, to) {
    const src = savePath(from);
    const dst = savePath(to);
    const bytes = this.get(src);
    if (!bytes) {
      throw new Error("CMVS_SAVE_NOT_FOUND");
    }
    if (src === dst) return false;
    if (isTransientPath(src)) {
      this.transient.delete(src);
    } else {
      this.files.delete(src);
      this.encoded.delete(src);
      this.revision += 1;
      if (!this.changedAt) {
        this.changedAt = Date.now();
      }
    }
    if (isTransientPath(dst)) {
      this.transient.set(dst, bytes);
      return !isTransientPath(src);
    }
    this.write(dst, bytes);
    return true;
  }

  status(now = Date.now(), immediate = false) {
    const progress = [...this.files].some(([path, bytes]) => isProgressSave(path, bytes));
    const dirty = this.revision !== this.acknowledged;
    const hasNewSavePoint = this.savePoint !== this.acknowledgedSavePoint;
    const systemReady = this.changedAt > 0 && now - this.changedAt >= systemSyncDelayMs;
    return {
      progress,
      revision: String(this.revision),
      changed: dirty && (immediate || hasNewSavePoint || systemReady),
    };
  }

  acknowledge(revision) {
    if (String(this.revision) === revision) {
      this.acknowledged = this.revision;
      this.acknowledgedSavePoint = this.savePoint;
      this.changedAt = 0;
    }
  }

  export() {
    if (!this.status().progress) throw new Error("CMVS_NO_SAVE");
    const files = [...this.files]
      .sort(([a], [b]) => (a < b ? -1 : 1))
      .map(([path, bytes]) => {
        let data = this.encoded.get(path);
        if (data === undefined) {
          data = base64(bytes);
          this.encoded.set(path, data);
        }
        return {path, data};
      });
    let jsonLen = JSON.stringify({
      format: "cmvs-save-files",
      version: 1,
      scope: this.scope,
      files: [],
    }).length;
    for (let i = 0; i < files.length; i++) {
      if (i > 0) jsonLen += 1;
      jsonLen += 19 + JSON.stringify(files[i].path).length + files[i].data.length;
    }
    if (jsonLen > maximum) throw new Error("CMVS_SAVE_LIMIT");
    const snapshot = {
      format: "cmvs-save-files",
      version: 1,
      scope: this.scope,
      files,
    };
    const unchanged = this.savePoint === this.capturedSavePoint;
    this.capturedSavePoint = this.savePoint;
    return {
      snapshot,
      revision: String(this.revision),
      ...(unchanged ? {screenshot: "UNCHANGED"} : {}),
    };
  }
}
