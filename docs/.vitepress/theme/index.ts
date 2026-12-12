import type { Theme } from "vitepress";
import "@fontsource/ibm-plex-sans/latin-400.css";
import "@fontsource/ibm-plex-sans/latin-600.css";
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
