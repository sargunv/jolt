import type { Theme } from "vitepress";
import "@fontsource-variable/bricolage-grotesque";
import "@fontsource/ibm-plex-mono/latin-400.css";
import Layout from "./Layout.vue";
import Benchmark from "./Benchmark.vue";
import "./site.css";

export default {
  Layout,
  enhanceApp({ app }) {
    app.component("Benchmark", Benchmark);
  },
} satisfies Theme;
