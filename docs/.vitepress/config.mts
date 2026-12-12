import { defineConfig } from "vitepress";

const base = process.env.VITEPRESS_BASE ?? "/";

export default defineConfig({
  base,
  scrollOffset: 90,
  title: "Jolt",
  description:
    "Format Java with one native binary or the dprint plugin. Try Jolt locally in your browser.",
  head: [["link", { rel: "icon", type: "image/svg+xml", href: base + "jolt.svg" }]],
  vite: { resolve: { dedupe: ["@codemirror/state", "@codemirror/view"] } },
  markdown: {
    headers: { level: [2, 3] },
    theme: { light: "github-light", dark: "github-dark" },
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
