import { defineConfig } from "vitepress";

const base = process.env.VITEPRESS_BASE ?? "/";

export default defineConfig({
  base,
  scrollOffset: { selector: ".mast", padding: 32 },
  title: "Jolt",
  description:
    "Format Java with one native binary or the dprint plugin. Try Jolt locally in your browser.",
  head: [["link", { rel: "icon", type: "image/svg+xml", href: base + "jolt.svg" }]],
  vite: { resolve: { dedupe: ["@codemirror/state", "@codemirror/view"] } },
  markdown: {
    headers: { level: [2, 3] },
    theme: {
      name: "jolt",
      type: "light",
      colors: { "editor.foreground": "var(--ink)", "editor.background": "var(--tint)" },
      tokenColors: [
        { scope: ["keyword", "storage"], settings: { foreground: "var(--keyword)" } },
        {
          scope: ["entity.name.type", "support.type", "storage.type.java", "entity.name.class"],
          settings: { foreground: "var(--type)" },
        },
        { scope: ["string", "constant"], settings: { foreground: "var(--literal)" } },
        { scope: ["comment"], settings: { foreground: "var(--muted)" } },
        {
          scope: ["entity.name.function", "support.function"],
          settings: { foreground: "var(--method)" },
        },
      ],
    },
  },
  themeConfig: {
    search: {
      provider: "local",
      options: {
        translations: {
          button: {
            buttonText: "Search docs",
            buttonAriaLabel: "Search documentation",
          },
        },
      },
    },
  },
});
