import type { Diagnostic } from "@codemirror/lint";

export const defaults = { lineWidth: 80, indentWidth: 2, useTabs: false };
export type Options = typeof defaults;
export const samples = {
  "Stream pipeline": `import java.util.List;
import java.util.Comparator;

record Track(String title,int plays) {
    static List<String> titles(List<Track> tracks){
      return tracks.stream()
        .filter(t->t.plays()>0)
        .sorted(Comparator.comparingInt(Track::plays))
        .map(Track::title).limit(10).toList();
    }
}`,
  Javadoc: `class Playlist {
  /** Adds a track to the end of this playlist, keeping the order of the other tracks intact.
   * @param track the track to add to this playlist
   * @return the updated playlist, ready for playback
   */
  Playlist add(Track track){ tracks.add(track);return this; }
}`,
  Markdown: `/// Plays tracks in order and remembers the last position so playback can resume after a pause.
///
/// - Call \`play()\` to begin.
/// - Call \`pause()\` to stop.
interface Player{void play(); void pause();}`,
  "Records and switch": `sealed interface Event {
 record Play(String title) implements Event{}
 record Pause() implements Event{}
 static String describe(Event e){
 return switch(e){
 case Play(var title)->"Playing "+title;
 case Pause p->"Paused";};
 }
}`,
  "Try with resources": `class Library {
 void load() throws IOException{
 try (BufferedReader reader = Files.newBufferedReader(path, StandardCharsets.UTF_8); var output = openOutput()) {
 reader.lines().map(String::trim).forEach(output::add);
 }
 }
}`,
};

export type Request = {
  id: number;
  source: string;
  options: Options;
  snippet: boolean;
  diff: boolean;
};
export type Result = {
  id: number;
  wrapped?: string;
  error?: string;
  output?: string;
  elapsed?: number;
  changes?: { added: boolean; removed: boolean; value: string }[];
};

export function permalink(source: string, options = defaults, snippet = false) {
  const data = new URLSearchParams({
    code: source,
    width: String(options.lineWidth),
    indent: String(options.indentWidth),
  });
  if (options.useTabs) data.set("tabs", "1");
  if (snippet) data.set("snippet", "1");
  return "#play?" + data;
}

export function readLink(hash: string) {
  if (!hash.startsWith("#play?")) return;
  const data = new URLSearchParams(hash.slice(6));
  const source = data.get("code");
  if (source === null) return;
  function number(key: string, fallback: number, max: number) {
    const n = Number(data.get(key));
    return Number.isInteger(n) && n > 0 && n <= max ? n : fallback;
  }
  return {
    source: source.replace(/\r\n?/g, "\n"),
    snippet: data.get("snippet") === "1",
    options: {
      lineWidth: number("width", defaults.lineWidth, 65535),
      indentWidth: number("indent", defaults.indentWidth, 255),
      useTabs: data.get("tabs") === "1",
    },
  };
}

// Rust reports one-based UTF-8 byte columns. CodeMirror uses UTF-16 offsets.
// Visit each line once, even when it has many errors.
export function diagnostics(source: string, message: string): Diagnostic[] {
  const errors = Array.from(
    message.matchAll(/^(\d+):(\d+): [^:]+: (.*)$/gm),
    ([, line, column, text]) => ({ line: Number(line), column: Number(column), text }),
  );
  errors.sort((a, b) => a.line - b.line || a.column - b.column);
  const marks: Diagnostic[] = [];
  let line = 1,
    column = 1,
    from = 0;
  for (const error of errors) {
    while (from < source.length && (line < error.line || column < error.column)) {
      const ch = source.codePointAt(from)!;
      if (ch === 10) {
        line++;
        column = 1;
      } else {
        column += ch < 128 ? 1 : ch < 2048 ? 2 : ch < 65536 ? 3 : 4;
      }
      from += ch > 65535 ? 2 : 1;
    }
    const to = Math.min(source.length, from + ((source.codePointAt(from) ?? 0) > 65535 ? 2 : 1));
    marks.push({ from, to, severity: "error", message: error.text });
  }
  return marks;
}
