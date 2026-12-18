/**
 * @fileoverview Branch-complete (`100.00%` function, line, and branch) `node:test` suite
 * for `coblang`'s generated zero-dependency ESM WebAssembly host glue (`<stem>.mjs`).
 */

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

/**
 * Encodes an unsigned integer as unsigned LEB128 bytes.
 * @param {number} value - Non-negative integer to encode.
 * @returns {number[]} Unsigned LEB128 byte sequence.
 */
function uleb128(value) {
  const out = [];
  let v = value >>> 0;
  do {
    let byte = v & 0x7f;
    v >>>= 7;
    if (v !== 0) byte |= 0x80;
    out.push(byte);
  } while (v !== 0);
  return out;
}

/**
 * Encodes a UTF-8 string with an unsigned LEB128 byte-length prefix.
 * @param {string} text - String to encode.
 * @returns {number[]} Length-prefixed UTF-8 bytes.
 */
function encodeWasmStr(text) {
  const bytes = Array.from(new TextEncoder().encode(text));
  return [...uleb128(bytes.length), ...bytes];
}

/**
 * Wraps `payload` in a WebAssembly binary section with `sectionId`.
 * @param {number} sectionId - WebAssembly binary section ID (`1..11`).
 * @param {number[]} payload - Raw section payload bytes.
 * @returns {number[]} Encoded section bytes.
 */
function encodeSection(sectionId, payload) {
  return [sectionId, ...uleb128(payload.length), ...payload];
}

/**
 * Builds a minimal valid WebAssembly binary importing `(mod, name, params, results)` functions,
 * optionally defining 1 page of exported linear `memory`, and re-exporting imported functions.
 *
 * @param {Array<{mod: string, name: string, exportAs: string, params: number[], results: number[]}>} funcSpecs - Imported/re-exported function descriptors (`0x7f` = `i32`, `0x7e` = `i64`).
 * @param {boolean} withMemory - When `true`, defines and exports `(memory 1)` as `"memory"`.
 * @returns {Uint8Array} Valid WebAssembly binary module bytes.
 */
function buildReexportWasmModule(funcSpecs, withMemory) {
  const typeSectionBody = [...uleb128(funcSpecs.length)];
  for (const spec of funcSpecs) {
    typeSectionBody.push(
      0x60,
      ...uleb128(spec.params.length),
      ...spec.params,
      ...uleb128(spec.results.length),
      ...spec.results,
    );
  }

  const importSectionBody = [...uleb128(funcSpecs.length)];
  funcSpecs.forEach((spec, idx) => {
    importSectionBody.push(
      ...encodeWasmStr(spec.mod),
      ...encodeWasmStr(spec.name),
      0x00,
      ...uleb128(idx),
    );
  });

  const exportEntries = [];
  if (withMemory) {
    exportEntries.push([...encodeWasmStr("memory"), 0x02, 0x00]);
  }
  funcSpecs.forEach((spec, idx) => {
    if (spec.exportAs.length > 0) {
      exportEntries.push([...encodeWasmStr(spec.exportAs), 0x00, ...uleb128(idx)]);
    }
  });
  const exportSectionBody = [...uleb128(exportEntries.length), ...exportEntries.flat()];

  const bytes = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
  if (funcSpecs.length > 0) {
    bytes.push(...encodeSection(1, typeSectionBody));
    bytes.push(...encodeSection(2, importSectionBody));
  }
  if (withMemory) {
    bytes.push(...encodeSection(5, [0x01, 0x00, 0x01]));
  }
  if (exportEntries.length > 0) {
    bytes.push(...encodeSection(7, exportSectionBody));
  }
  return new Uint8Array(bytes);
}

const I32 = 0x7f;
const I64 = 0x7e;

const WASI_SPECS = [
  { name: "args_sizes_get", params: [I32, I32], results: [I32] },
  { name: "args_get", params: [I32, I32], results: [I32] },
  { name: "environ_sizes_get", params: [I32, I32], results: [I32] },
  { name: "environ_get", params: [I32, I32], results: [I32] },
  { name: "clock_time_get", params: [I32, I64, I32], results: [I32] },
  { name: "random_get", params: [I32, I32], results: [I32] },
  { name: "fd_write", params: [I32, I32, I32, I32], results: [I32] },
  { name: "fd_read", params: [I32, I32, I32, I32], results: [I32] },
  { name: "fd_close", params: [I32], results: [I32] },
  { name: "fd_fdstat_get", params: [I32, I32], results: [I32] },
  { name: "fd_fdstat_set_flags", params: [I32, I32], results: [I32] },
  { name: "fd_prestat_get", params: [I32, I32], results: [I32] },
  { name: "fd_prestat_dir_name", params: [I32, I32, I32], results: [I32] },
  { name: "fd_seek", params: [I32, I64, I32, I32], results: [I32] },
  { name: "fd_sync", params: [I32], results: [I32] },
  { name: "fd_tell", params: [I32, I32], results: [I32] },
  { name: "fd_filestat_get", params: [I32, I32], results: [I32] },
  { name: "fd_filestat_set_size", params: [I32, I64], results: [I32] },
  { name: "fd_readdir", params: [I32, I32, I32, I64, I32], results: [I32] },
  { name: "path_open", params: [I32, I32, I32, I32, I32, I64, I64, I32, I32], results: [I32] },
  { name: "path_filestat_get", params: [I32, I32, I32, I32, I32], results: [I32] },
  { name: "path_unlink_file", params: [I32, I32, I32], results: [I32] },
  { name: "path_rename", params: [I32, I32, I32, I32, I32, I32], results: [I32] },
  { name: "path_create_directory", params: [I32, I32, I32], results: [I32] },
  { name: "path_remove_directory", params: [I32, I32, I32], results: [I32] },
  { name: "sched_yield", params: [], results: [I32] },
  { name: "poll_oneoff", params: [I32, I32, I32, I32], results: [I32] },
  { name: "proc_exit", params: [I32], results: [] },
].map((s) => ({
  mod: "wasi_snapshot_preview1",
  name: s.name,
  exportAs: `wasi_${s.name}`,
  params: s.params,
  results: s.results,
}));

const gluePath = process.env.COBLANG_TEST_GLUE_MJS;
if (!gluePath || !fs.existsSync(gluePath)) {
  throw new Error("COBLANG_TEST_GLUE_MJS must point to a generated `<stem>.mjs` file");
}
const glueMod = await import(pathToFileURL(path.resolve(gluePath)).href);
const { MemoryVfs, instantiateCoblangModule } = glueMod;

test("MemoryVfs CRUD and WASI Preview 1 syscall coverage", async () => {
  const vfs = new MemoryVfs();
  vfs.mountFile("a.txt", "hello");
  vfs.mountFile("b.bin", new Uint8Array([1, 2, 3]));
  assert.deepEqual(vfs.readFile("a.txt"), new TextEncoder().encode("hello"));
  assert.equal(vfs.readFile("missing.txt"), null);
  assert.equal(vfs.unlinkFile("b.bin"), true);
  assert.equal(vfs.unlinkFile("b.bin"), false);
  assert.equal(Array.from(vfs.entries()).length, 1);
  vfs.reset();
  assert.equal(Array.from(vfs.entries()).length, 0);

  // Missing memory rejection
  const noMemWasm = buildReexportWasmModule([], false);
  await assert.rejects(() => instantiateCoblangModule(noMemWasm), /WebAssembly\.Memory/);

  // Bare WASI module (no coblang_wasm_* hooks) exercising default options & undefined options
  const bareWasm = buildReexportWasmModule(WASI_SPECS, true);
  const instDefault = await instantiateCoblangModule(bareWasm);
  assert.equal(instDefault.runMain(), 0);
  instDefault.wizerInitialize();
  await assert.rejects(async () => instDefault.calcTax(0), /Missing COBOL WASM export/);
  assert.throws(() => instDefault.alloc(8), /coblang_wasm_alloc/);
  instDefault.dealloc(0, 8);
  instDefault.dealloc(16, 8);
  assert.equal(instDefault.getScreenSnapshot().split("\n").length, 24);

  // Explicit undefined options + Response & PromiseLike<Response> & WebAssembly.Module sources
  const preVfs = new MemoryVfs();
  preVfs.mountFile("seed.dat", "SEED");
  const resp = new Response(bareWasm, { headers: { "content-type": "application/wasm" } });
  const instStream = await instantiateCoblangModule(resp, undefined);
  assert.equal(instStream.runMain(), 0);

  const instPromiseResp = await instantiateCoblangModule(
    Promise.resolve(new Response(bareWasm, { headers: { "content-type": "application/wasm" } })),
    {
      vfs: preVfs,
      args: ["prog.wasm", "arg1"],
      env: { KEEP: "yes", SKIP_UNDEF: undefined, EMPTY_OBJ: "1" },
    },
  );
  assert.deepEqual(instPromiseResp.readFile("seed.dat"), new TextEncoder().encode("SEED"));
  assert.equal(instPromiseResp.unlinkFile("seed.dat"), true);
  instPromiseResp.resetVfs();

  const dv = new DataView(instPromiseResp.memory.buffer);
  const u8 = new Uint8Array(instPromiseResp.memory.buffer);
  const ex = instPromiseResp.exports;

  // args_sizes_get & args_get
  assert.equal(ex.wasi_args_sizes_get(0, 4), 0);
  assert.equal(dv.getUint32(0, true), 2);
  assert.equal(ex.wasi_args_get(16, 64), 0);

  // environ_sizes_get & environ_get (verifies undefined env value filtered out)
  assert.equal(ex.wasi_environ_sizes_get(0, 4), 0);
  assert.equal(dv.getUint32(0, true), 2);
  assert.equal(ex.wasi_environ_get(16, 128), 0);

  // clock_time_get (live Date.now() and pinned setUnixClock)
  assert.equal(ex.wasi_clock_time_get(0, 0n, 256), 0);
  assert.ok(dv.getBigUint64(256, true) > 0n);
  instPromiseResp.setUnixClock(1700000000);
  instPromiseResp.setUnixClock(1700000000, undefined);
  instPromiseResp.setUnixClock(1700000000, 500);
  assert.equal(ex.wasi_clock_time_get(0, 0n, 256), 0);
  assert.equal(dv.getBigUint64(256, true), 1700000000n * 1000000000n + 500n);

  // random_get with Web Crypto and with fallback LCG when crypto is unavailable
  assert.equal(ex.wasi_random_get(300, 8), 0);
  const origCryptoDesc = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  Object.defineProperty(globalThis, "crypto", { value: undefined, configurable: true });
  try {
    assert.equal(ex.wasi_random_get(320, 4), 0);
    assert.equal(u8[320], 17);
  } finally {
    if (origCryptoDesc) Object.defineProperty(globalThis, "crypto", origCryptoDesc);
  }

  // fd_write (fd=1, fd=2, fd=3) & takeStdout/takeStderr fallback
  u8.set(new TextEncoder().encode("OUT!ERR!"), 400);
  dv.setUint32(500, 400, true);
  dv.setUint32(504, 4, true);
  assert.equal(ex.wasi_fd_write(1, 500, 1, 520), 0);
  dv.setUint32(500, 404, true);
  assert.equal(ex.wasi_fd_write(2, 500, 1, 520), 0);
  assert.equal(ex.wasi_fd_write(3, 500, 1, 520), 0);
  assert.equal(instPromiseResp.takeStdout(), "OUT!");
  assert.equal(instPromiseResp.takeStderr(), "ERR!");

  // fd_read (fd != 0 -> EBADF 8; fd == 0 with string + Uint8Array feedStdin)
  assert.equal(ex.wasi_fd_read(1, 500, 1, 520), 8);
  instPromiseResp.feedStdin("AB");
  instPromiseResp.feedStdin(new Uint8Array([67]));
  dv.setUint32(500, 600, true);
  dv.setUint32(504, 10, true);
  assert.equal(ex.wasi_fd_read(0, 500, 1, 520), 0);
  assert.equal(dv.getUint32(520, true), 3);
  assert.equal(new TextDecoder().decode(u8.subarray(600, 603)), "ABC");

  // Remaining WASI Preview 1 stubs
  assert.equal(ex.wasi_fd_close(3), 0);
  assert.equal(ex.wasi_fd_fdstat_get(0, 700), 0);
  assert.equal(ex.wasi_fd_fdstat_set_flags(0, 0), 0);
  assert.equal(ex.wasi_fd_prestat_get(3, 700), 8);
  assert.equal(ex.wasi_fd_prestat_dir_name(3, 700, 8), 8);
  assert.equal(ex.wasi_fd_seek(3, 0n, 0, 700), 70);
  assert.equal(ex.wasi_fd_sync(3), 0);
  assert.equal(ex.wasi_fd_tell(3, 700), 70);
  assert.equal(ex.wasi_fd_filestat_get(3, 700), 8);
  assert.equal(ex.wasi_fd_filestat_set_size(3, 0n), 8);
  assert.equal(ex.wasi_fd_readdir(3, 700, 64, 0n, 700), 8);
  assert.equal(ex.wasi_path_open(3, 0, 0, 0, 0, 0n, 0n, 0, 700), 44);
  assert.equal(ex.wasi_path_filestat_get(3, 0, 0, 0, 700), 44);
  assert.equal(ex.wasi_path_unlink_file(3, 0, 0), 44);
  assert.equal(ex.wasi_path_rename(3, 0, 0, 3, 0, 0), 44);
  assert.equal(ex.wasi_path_create_directory(3, 0, 0), 44);
  assert.equal(ex.wasi_path_remove_directory(3, 0, 0), 44);
  assert.equal(ex.wasi_sched_yield(), 0);
  assert.equal(ex.wasi_poll_oneoff(0, 0, 0, 700), 52);
});

test("Full guest runtime hooks, WasiProcExit, reactor _initialize, and COBOL export dispatch", async () => {
  const hookSpecs = [
    ...WASI_SPECS,
    { mod: "host", name: "alloc", exportAs: "coblang_wasm_alloc", params: [I32], results: [I32] },
    { mod: "host", name: "dealloc", exportAs: "coblang_wasm_dealloc", params: [I32, I32], results: [] },
    { mod: "host", name: "vfs_mount", exportAs: "coblang_wasm_vfs_mount", params: [I32, I32, I32, I32], results: [] },
    { mod: "host", name: "vfs_read_len", exportAs: "coblang_wasm_vfs_read_len", params: [I32, I32], results: [I32] },
    { mod: "host", name: "vfs_read_copy", exportAs: "coblang_wasm_vfs_read_copy", params: [I32, I32, I32, I32], results: [] },
    { mod: "host", name: "vfs_unlink", exportAs: "coblang_wasm_vfs_unlink", params: [I32, I32], results: [I32] },
    { mod: "host", name: "vfs_reset", exportAs: "coblang_wasm_vfs_reset", params: [], results: [] },
    { mod: "host", name: "stdin_feed", exportAs: "coblang_wasm_stdin_feed", params: [I32, I32], results: [] },
    { mod: "host", name: "stdout_len", exportAs: "coblang_wasm_stdout_len", params: [], results: [I32] },
    { mod: "host", name: "stdout_drain", exportAs: "coblang_wasm_stdout_drain", params: [I32, I32], results: [I32] },
    { mod: "host", name: "stderr_len", exportAs: "coblang_wasm_stderr_len", params: [], results: [I32] },
    { mod: "host", name: "stderr_drain", exportAs: "coblang_wasm_stderr_drain", params: [I32, I32], results: [I32] },
    { mod: "host", name: "set_clock", exportAs: "coblang_wasm_set_unix_epoch_secs", params: [I64, I32], results: [] },
    { mod: "host", name: "screen_snap", exportAs: "coblang_wasm_screen_snapshot", params: [I32, I32], results: [I32] },
    { mod: "host", name: "init", exportAs: "_initialize", params: [], results: [] },
    { mod: "host", name: "main", exportAs: "main", params: [I32, I32], results: [I32] },
    { mod: "host", name: "wizer", exportAs: "wizer.initialize", params: [], results: [] },
    { mod: "host", name: "calc_tax", exportAs: "CALC_TAX", params: [I32], results: [I32] },
  ];

  let bump = 1024;
  let readLenMode = 3;
  let unlinkRc = 0;
  let outLen = 0;
  let errLen = 0;
  let initCount = 0;
  let wizerCount = 0;
  /** @type {WebAssembly.Memory | null} */
  let boundMem = null;

  const compiledMod = new WebAssembly.Module(buildReexportWasmModule(hookSpecs, true));
  const inst = await instantiateCoblangModule(compiledMod, {
    imports: {
      host: {
        alloc(n) {
          const p = bump;
          bump += (n + 7) & ~7;
          return p;
        },
        dealloc(_p, _n) {},
        vfs_mount() {},
        vfs_read_len() { return readLenMode; },
        vfs_read_copy(_pp, _pl, outPtr, len) {
          if (boundMem) new Uint8Array(boundMem.buffer, outPtr, len).set([9, 8, 7].slice(0, len));
        },
        vfs_unlink() { return unlinkRc; },
        vfs_reset() {},
        stdin_feed() {},
        stdout_len() { return outLen; },
        stdout_drain(ptr, _cap) {
          const b = new TextEncoder().encode("HI");
          if (boundMem) new Uint8Array(boundMem.buffer, ptr, b.length).set(b);
          return b.length;
        },
        stderr_len() { return errLen; },
        stderr_drain(ptr, _cap) {
          const b = new TextEncoder().encode("ER");
          if (boundMem) new Uint8Array(boundMem.buffer, ptr, b.length).set(b);
          return b.length;
        },
        set_clock() {},
        screen_snap(ptr, _cap) {
          const b = new TextEncoder().encode("ROW1");
          if (boundMem) new Uint8Array(boundMem.buffer, ptr, b.length).set(b);
          return b.length;
        },
        init() { initCount += 1; },
        main() { return 7; },
        wizer() { wizerCount += 1; },
        calc_tax(x) { return x + 100; },
      },
    },
  });
  boundMem = inst.memory;

  // Empty & non-empty mountFile (hits `bytes.length || 1` fallback when mounting "")
  inst.mountFile("empty.dat", "");
  inst.mountFile("bin.dat", new Uint8Array([4, 5]));

  // readFile: len > 0, len === 0, len < 0
  assert.deepEqual(inst.readFile("bin.dat"), new Uint8Array([9, 8, 7]));
  readLenMode = 0;
  assert.deepEqual(inst.readFile("empty.dat"), new Uint8Array(0));
  readLenMode = -1;
  assert.equal(inst.readFile("nope.dat"), null);

  // unlinkFile: guest returns 0 vs guest returns -1 falling back to host `removed`
  unlinkRc = 0;
  assert.equal(inst.unlinkFile("untracked.dat"), true);
  unlinkRc = -1;
  assert.equal(inst.unlinkFile("bin.dat"), true);
  assert.equal(inst.unlinkFile("bin.dat"), false);
  inst.resetVfs();

  // feedStdin, takeStdout (0 & >0), takeStderr (0 & >0), setUnixClock, getScreenSnapshot
  inst.feedStdin("line\n");
  inst.feedStdin(new Uint8Array([10]));
  assert.equal(inst.takeStdout(), "");
  outLen = 2;
  assert.equal(inst.takeStdout(), "HI");
  assert.equal(inst.takeStderr(), "");
  errLen = 2;
  assert.equal(inst.takeStderr(), "ER");
  inst.setUnixClock(1700000000n, 25);
  assert.equal(inst.getScreenSnapshot(), "ROW1");

  // wizerInitialize, calcTax twice (verifying _initialize runs once), and reactor runMain
  inst.wizerInitialize();
  assert.equal(wizerCount, 1);
  assert.equal(inst.calcTax(23), 123);
  assert.equal(inst.calcTax(24), 124);
  assert.equal(initCount, 1);
  assert.equal(inst.runMain(), 7);

  // Command `_start` normal exit, `WasiProcExit(42)` exit, and non-WASI error rethrow
  const startSpecs = [
    ...WASI_SPECS,
    { mod: "host", name: "start", exportAs: "_start", params: [], results: [] },
    { mod: "host", name: "calc_tax", exportAs: "CALC_TAX", params: [I32], results: [I32] },
  ];
  const startMod = new WebAssembly.Module(buildReexportWasmModule(startSpecs, true));
  let startBehavior = "ok";
  /** @type {any} */
  let cmdInst = null;
  cmdInst = await instantiateCoblangModule(startMod, {
    imports: {
      host: {
        start() {
          if (startBehavior === "exit42") cmdInst.exports.wasi_proc_exit(42);
          if (startBehavior === "boom") throw new TypeError("unexpected trap");
        },
        calc_tax(x) { return x * 2; },
      },
    },
  });
  assert.equal(cmdInst.calcTax(5), 10);
  assert.equal(cmdInst.runMain(), 0);
  startBehavior = "exit42";
  assert.equal(cmdInst.runMain(), 42);
  startBehavior = "boom";
  assert.throws(() => cmdInst.runMain(), /unexpected trap/);
});
