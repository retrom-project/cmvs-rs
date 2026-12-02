// Synchronous Worker virtual filesystem for CMVS/CVNS over Retrom Content I/O + SaveStore.
const DEFAULT_BLOCK_BYTES = 64 * 1024;
const DEFAULT_CACHE_BYTES = 16 * 1024 * 1024;

export class CmvsVfs {
  constructor(files, saveStore, readRange, options = {}) {
    this.files = new Map();
    this.directories = new Set(["/", "/game", "/user"]);
    this.saveStore = saveStore;
    this.readRange = readRange;
    this.onSaveChange = options.onSaveChange ?? (() => {});
    this.blockSize = options.blockSize ?? DEFAULT_BLOCK_BYTES;
    this.maxCacheBytes = options.maxCacheBytes ?? DEFAULT_CACHE_BYTES;
    this.blockCache = new Map();
    this.cacheBytes = 0;

    for (let i = 0; i < files.length; i++) {
      const entry = files[i];
      const normalized = this.normalizePath("/game/" + entry.path);
      if (this.files.has(normalized)) {
        throw new Error("CMVS_DUPLICATE_FILE_PATH: " + entry.path);
      }
      if (!Number.isSafeInteger(entry.sizeBytes) || entry.sizeBytes < 0) {
        throw new Error("CMVS_FILE_SIZE_INVALID: " + entry.path);
      }
      this.addParents(normalized);
      this.files.set(normalized, {id: i, sizeBytes: entry.sizeBytes, path: entry.path});
    }

    for (const rel of saveStore.files.keys()) {
      this.addParents(this.normalizePath("/user/" + rel));
    }
  }

  normalizePath(value) {
    if (typeof value !== "string" || !value.startsWith("/") || value.includes("\\") || value.includes("\0")) {
      throw new Error("CMVS_INVALID_VIRTUAL_PATH");
    }
    const parts = value.split("/").filter(Boolean);
    if (parts.some(p => p === "." || p === ".." || p.includes(":"))) {
      throw new Error("CMVS_INVALID_VIRTUAL_PATH");
    }
    return "/" + parts.join("/").toLowerCase();
  }

  addParents(path) {
    const parts = path.split("/");
    for (let i = 1; i < parts.length; i++) {
      this.directories.add(parts.slice(0, i).join("/") || "/");
    }
  }

  userRelative(path) {
    if (!path.startsWith("/user/")) {
      throw new Error("CMVS_GAME_DATA_READ_ONLY");
    }
    return path.slice("/user/".length);
  }

  getCachedBlock(file, blockIndex) {
    const key = `${file.id}:${blockIndex}`;
    const existing = this.blockCache.get(key);
    if (existing !== undefined) {
      // Refresh LRU position.
      this.blockCache.delete(key);
      this.blockCache.set(key, existing);
      return existing;
    }
    const offset = blockIndex * this.blockSize;
    const length = Math.min(this.blockSize, file.sizeBytes - offset);
    if (length <= 0) return new Uint8Array(0);
    const bytes = this.readRange(file.id, offset, length);
    if (bytes.length !== length) {
      throw new Error("CMVS_SHORT_READ");
    }
    if (this.maxCacheBytes >= this.blockSize) {
      while (this.cacheBytes + bytes.length > this.maxCacheBytes && this.blockCache.size > 0) {
        const oldestKey = this.blockCache.keys().next().value;
        const oldest = this.blockCache.get(oldestKey);
        this.blockCache.delete(oldestKey);
        this.cacheBytes -= oldest.length;
      }
      this.blockCache.set(key, bytes);
      this.cacheBytes += bytes.length;
    }
    return bytes;
  }

  size = rawPath => {
    const path = this.normalizePath(rawPath);
    if (path.startsWith("/user/")) {
      const bytes = this.saveStore.get(path.slice("/user/".length));
      if (bytes !== undefined) return bytes.length;
      return this.directories.has(path) ? -2 : -1;
    }
    const file = this.files.get(path);
    if (file !== undefined) return file.sizeBytes;
    return this.directories.has(path) ? -2 : -1;
  };

  read = (rawPath, offset, length) => {
    const path = this.normalizePath(rawPath);
    if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(length) || length < 0) {
      throw new Error("CMVS_INVALID_READ_RANGE");
    }
    if (path.startsWith("/user/")) {
      const bytes = this.saveStore.get(path.slice("/user/".length));
      if (bytes === undefined) throw new Error("CMVS_FILE_NOT_FOUND: " + path);
      return bytes.slice(offset, offset + length);
    }
    const file = this.files.get(path);
    if (file === undefined) throw new Error("CMVS_FILE_NOT_FOUND: " + path);
    if (offset >= file.sizeBytes || length === 0) return new Uint8Array(0);
    const clamped = Math.min(length, file.sizeBytes - offset);
    // Large multi-block reads (>= 2 blocks) stream directly without evicting hot metadata blocks.
    if (clamped >= this.blockSize * 2) {
      return this.readRange(file.id, offset, clamped);
    }
    const startBlock = Math.floor(offset / this.blockSize);
    const endBlock = Math.floor((offset + clamped - 1) / this.blockSize);
    if (startBlock === endBlock) {
      const block = this.getCachedBlock(file, startBlock);
      const localOffset = offset - startBlock * this.blockSize;
      return block.slice(localOffset, localOffset + clamped);
    }
    const out = new Uint8Array(clamped);
    let written = 0;
    for (let blockIndex = startBlock; blockIndex <= endBlock; blockIndex++) {
      const block = this.getCachedBlock(file, blockIndex);
      const blockStart = blockIndex * this.blockSize;
      const sliceStart = Math.max(0, offset - blockStart);
      const sliceEnd = Math.min(block.length, offset + clamped - blockStart);
      out.set(block.subarray(sliceStart, sliceEnd), written);
      written += sliceEnd - sliceStart;
    }
    return out;
  };

  write = (rawPath, offset, bytes) => {
    const path = this.normalizePath(rawPath);
    const rel = this.userRelative(path);
    if (this.saveStore.writeAt(rel, offset, bytes)) {
      this.onSaveChange();
    }
  };

  operation = (op, rawPath, rawTarget) => {
    const path = this.normalizePath(rawPath);
    if (op === "mkdir") {
      if (path !== "/user") this.userRelative(path);
      for (let dir = path; dir !== "/user"; dir = dir.slice(0, dir.lastIndexOf("/"))) {
        if (dir.startsWith("/user/") && this.saveStore.has(dir.slice("/user/".length))) {
          throw new Error("CMVS_EXPECTED_DIRECTORY");
        }
      }
      this.addParents(path + "/");
      this.directories.add(path);
      return;
    }
    const rel = this.userRelative(path);
    if (op === "truncate") {
      const parent = path.slice(0, path.lastIndexOf("/"));
      if (!this.directories.has(parent) || this.directories.has(path)) {
        throw new Error("CMVS_INVALID_FILE_DESTINATION");
      }
      if (this.saveStore.truncate(rel)) {
        this.onSaveChange();
      }
    } else if (op === "remove") {
      if (!this.saveStore.has(rel)) throw new Error("CMVS_FILE_NOT_FOUND");
      if (this.saveStore.remove(rel)) {
        this.onSaveChange();
      }
    } else if (op === "rename") {
      const target = this.normalizePath(rawTarget);
      const targetRel = this.userRelative(target);
      const targetParent = target.slice(0, target.lastIndexOf("/"));
      if (!this.directories.has(targetParent) || this.directories.has(target)) {
        throw new Error("CMVS_INVALID_RENAME_DESTINATION");
      }
      if (this.saveStore.rename(rel, targetRel)) {
        this.onSaveChange();
      }
    } else {
      throw new Error("CMVS_UNSUPPORTED_FS_OP");
    }
  };
}
