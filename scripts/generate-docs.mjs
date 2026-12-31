// Generate the CLI reference and both configuration schemas from one build.
import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const binary = join(root, "target", "docs", process.platform === "win32" ? "jolt.exe" : "jolt");
mkdirSync(dirname(binary), { recursive: true });
execFileSync("blood", ["build", "jolt_cli.main", "--dev", "-o", binary], {
  cwd: root,
  stdio: "inherit",
});

function jolt(...args) {
  return execFileSync(binary, args, { cwd: root, encoding: "utf8" });
}

function save(path, content) {
  mkdirSync(dirname(join(root, path)), { recursive: true });
  writeFileSync(join(root, path), content);
}

const commands = [
  [],
  ["format"],
  ["compile"],
  ["config"],
  ["config", "init"],
  ["config", "list"],
  ["config", "resolve"],
  ["config", "schema"],
  ["completions"],
];
let reference = "# CLI reference\n";
for (const command of commands) {
  reference += "\n## `" + ["jolt", ...command].join(" ") + "`\n\n";
  reference += "```text\n" + jolt(...command, "--help").trimEnd() + "\n```\n";
}
save("docs/reference/cli.md", reference);
save("docs/public/schemas/jolt-schema.json", jolt("config", "schema"));
save("docs/public/schemas/dprint-schema.json", jolt("config", "schema", "--dprint"));
