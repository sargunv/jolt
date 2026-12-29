// Exercise both dprint hosts with the same built Wasm module.
import { createContext } from "@dprint/formatter";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";

const path = resolve(process.argv[2] ?? "target/debug/plugin.wasm");
const wasm = new WebAssembly.Module(readFileSync(path));
const source = "class A { void call() { target.alpha(beta, gamma, delta); } }";

function project(t, options = {}, input = source) {
  const cwd = mkdtempSync(join(tmpdir(), "jolt-dprint-"));
  t.after(() => rmSync(cwd, { recursive: true }));
  const file = join(cwd, "A.java");
  writeFileSync(join(cwd, "dprint.json"), JSON.stringify({ plugins: [path], ...options }));
  writeFileSync(file, input);
  return {
    read: () => readFileSync(file, "utf8"),
    run(command, expected = 0) {
      const result = spawnSync("dprint", [command, "A.java"], { cwd, encoding: "utf8" });
      if (result.error) throw result.error;
      assert.equal(result.status, expected, result.stderr);
      return result.stderr;
    },
  };
}

test("check leaves unformatted files alone, fmt rewrites them", (t) => {
  const p = project(t);
  p.run("check", 20);
  assert.equal(p.read(), source);
  p.run("fmt");
  assert.match(p.read(), /\n  void call\(\) {\n/);
  p.run("check");
});

test("global settings apply unless overridden by the plugin", (t) => {
  const tabs = project(t, { lineWidth: 35, indentWidth: 4, jolt: { useTabs: true } });
  tabs.run("fmt");
  assert.match(tabs.read(), /\n\tvoid call\(\) {\n\t\ttarget.alpha\(\n/);
  const spaces = project(t, { useTabs: true, jolt: { useTabs: false, indentWidth: 4 } });
  spaces.run("fmt");
  assert.match(spaces.read(), /\n    void call\(\) {\n/);
});

test("syntax errors report their position without writing the file", (t) => {
  const p = project(t, {}, "class {\n");
  assert.match(p.run("fmt", 1), /1:7: java.parse.expected_syntax/);
  assert.equal(p.read(), "class {\n");
});

test("the playground can reuse one instance across overrides, errors and large files", () => {
  const plugin = createContext({ indentWidth: 4 }).addPlugin(wasm, { indentWidth: 3 });
  const format = (fileText, overrideConfig) =>
    plugin.formatText({ fileText, filePath: "Example.java", overrideConfig });
  assert.match(format(source, { useTabs: true }), /\n\tvoid call/);
  assert.throws(() => format("class {"), /1:7: java.parse.expected_syntax/);
  const chain = "class C { Object value = root" + ".method()".repeat(20000) + "; }";
  const formatted = format(chain);
  assert.equal(format(formatted), formatted);
  assert.match(format(source), /\n   void call/);
});

test("the host receives a diagnostic for each invalid setting", () => {
  const plugin = createContext().addPlugin(wasm, { useTabs: 1, lineWidth: 0, extra: true });
  assert.deepEqual(plugin.getConfigDiagnostics().map((d) => d.propertyName), ["useTabs", "lineWidth", "extra"]);
});

test("one Wasm instance keeps registered projects separate across replacements and releases", () => {
  const api = new WebAssembly.Instance(wasm).exports;
  const register = (id, indentWidth) => {
    const bytes = Buffer.from(JSON.stringify({ global: {}, plugin: { indentWidth } }));
    const start = api.clear_shared_bytes(bytes.length);
    new Uint8Array(api.memory.buffer, start, bytes.length).set(bytes);
    api.register_config(id);
  };
  const resolved = (id) => {
    const size = api.get_resolved_config(id);
    const start = api.get_shared_bytes_ptr();
    return JSON.parse(Buffer.from(api.memory.buffer, start, size).toString());
  };
  register(1, 3);
  register(2, 4);
  assert.equal(resolved(1).indentWidth, 3);
  register(1, 8);
  assert.equal(resolved(1).indentWidth, 8);
  api.release_config(1);
  assert.deepEqual(resolved(1), {});
  assert.equal(resolved(2).indentWidth, 4);
});
