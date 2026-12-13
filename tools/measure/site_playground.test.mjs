import assert from "node:assert/strict";
import { test } from "node:test";
import { decodeSharePayload } from "../../site/playground.js";
import { PLAYGROUND_EXAMPLES } from "../../site/wasm-adapter.js";
import init, { configure_json } from "../../site/wasm/wefti_wasm.js";

const encode = value => Buffer.from(JSON.stringify(value)).toString("base64url");

test("Share links use the same size limit when a reader opens them", (t) => {
  const payload = { files: { "CMakeLists.txt": "" } };
  const length = 12000 - JSON.stringify(payload).length;
  payload.files["CMakeLists.txt"] = " ".repeat(length);
  const encoded = encode(payload);
  assert.equal(encoded.length, 16000);
  assert.equal(decodeSharePayload(encoded).activeFile, "CMakeLists.txt");
  const decode = t.mock.method(globalThis, "atob");
  assert.equal(decodeSharePayload(encoded + "X"), null);
  assert.equal(decode.mock.callCount(), 0);
});

test("Only listed files and examples are selectable", () => {
  const files = { "CMakeLists.txt": "project(sample)" };
  for (const activeFile of ["constructor", "toString", "__proto__"]) {
    assert.equal(Object.hasOwn(PLAYGROUND_EXAMPLES, activeFile), false);
    const decoded = decodeSharePayload(encode({ files, activeFile }));
    assert.equal(Object.getPrototypeOf(decoded.files), null);
    assert.equal(decoded.activeFile, "CMakeLists.txt");
    const named = decodeSharePayload(encode({ files: { ...files, [activeFile]: "wefti" }, activeFile }));
    assert.equal(named.files[named.activeFile], "wefti");
  }
  for (const bad of [[], ["abc"], {}, { "/file": "a" }, { "file": 1 }]) {
    assert.equal(decodeSharePayload(encode({ files: bad })), null);
  }
});

test("The WebAssembly output budget covers both streams and resets for each run", async (t) => {
  await init();
  const memory = new WebAssembly.Memory({ initial: 17 });
  const data = new DataView(memory.buffer);
  data.setUint32(0, 16, true);
  const chunk = new Uint8Array(memory.buffer, 16, 1024 * 1024);
  let extra = true;
  t.mock.method(WebAssembly, "instantiate", async (_, { wasi_snapshot_preview1: wasi }) => ({
    exports: { memory, _start() {
      data.setUint32(4, chunk.length, true);
      chunk.fill(32);
      for (let i = 0; i < 8; i++) wasi.fd_write(i % 2 + 1, 0, 1, 8);
      if (extra) {
        data.setUint32(4, 1, true);
        wasi.fd_write(2, 0, 1, 8);
      }
    } }
  }));
  await assert.rejects(configure_json("{}"), /8 MiB limit/);
  extra = false;
  assert.equal((await configure_json("{}")).length, 4 * chunk.length);
});

test("The browser runtime still configures the sample project", async () => {
  await init();
  const files = PLAYGROUND_EXAMPLES["hello-cpp20"].files;
  const response = await configure_json(JSON.stringify({ files, generator: "Ninja", buildType: "Debug" }));
  assert.ok(JSON.parse(response).files["build.ninja"]);
});
