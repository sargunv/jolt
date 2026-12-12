import { createContext, type ContextFormatter } from "@dprint/formatter";
import { diffLines } from "diff";
import wasm from "./assets/jolt-plugin.wasm?url";
import type { Request, Result } from "./playground";

let formatter: Promise<ContextFormatter> | undefined;
let latest = 0;
self.onmessage = async ({ data }: MessageEvent<Request>) => {
  const { id, options, source, snippet, diff } = data;
  latest = id;
  const result: Result = { id };
  try {
    formatter ??= fetch(wasm).then((response) => createContext().addPluginStreaming(response));
    const plugin = await formatter;
    if (latest !== id) return;
    const format = (fileText: string) =>
      plugin.formatText({
        filePath: "Example.java",
        fileText,
        overrideConfig: options,
      });
    const start = performance.now();
    try {
      result.output = format(source);
    } catch (error) {
      // The style guide also tests expressions and statements as method bodies.
      if (!snippet) throw error;
      result.wrapped = "void example() {\n" + source + "\n}";
      result.output = format(result.wrapped);
    }
    result.elapsed = performance.now() - start;
    if (diff) {
      result.changes = diffLines(result.wrapped ?? source, result.output, {
        maxEditLength: 2000,
        timeout: 80,
      });
    }
  } catch (error) {
    result.error = error instanceof Error ? error.message : String(error);
    if (!/^\d+:\d+:/m.test(result.error)) formatter = undefined;
  }
  self.postMessage(result);
};
