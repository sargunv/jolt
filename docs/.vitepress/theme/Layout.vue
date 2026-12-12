<script setup lang="ts">
import { computed, defineAsyncComponent, ref, watch } from "vue";
import { Content, onContentUpdated, useData, withBase } from "vitepress";
import { VPNavBarSearch, VPSocialLink } from "vitepress/theme-without-fonts";
import Icon from "./Icon.vue";
import { permalink } from "./playground";

const Home = defineAsyncComponent(() => import("./Home.vue"));
const { page, frontmatter, isDark } = useData();
const links = [
  ["Overview", "guides/what-is-jolt"],
  ["Installation", "guides/installation"],
  ["Configuration", "guides/configuration"],
  ["Java style", "guides/style"],
  ["Integrations", "guides/integrations"],
  ["CLI reference", "reference/cli"],
  ["Formatter internals", "internals/formatter"],
];
const index = computed(() =>
  links.findIndex(([, path]) => page.value.relativePath === path + ".md"),
);
const open = ref(false);
const expanded = ref(false);
watch(page, () => {
  open.value = false;
  expanded.value = false;
});
const url = (path: string) => withBase("/" + path + ".html");

onContentUpdated(() => {
  if (page.value.relativePath !== "guides/style.md") return;
  for (const block of document.querySelectorAll<HTMLElement>("article .language-java")) {
    const code = block.querySelector("pre code")?.textContent;
    if (!code || block.querySelector(".try")) continue;
    const link = document.createElement("a");
    link.className = "try";
    link.textContent = "Try in playground";
    link.href = withBase("/") + permalink(code, undefined, true);
    block.append(link);
  }
});
</script>

<template>
  <a :inert="expanded" href="#main" class="skip">Skip to content</a>
  <header :inert="expanded" class="mast" @keydown.esc="open = false">
    <div class="frame topbar">
      <a :href="withBase('/')" class="wordmark"
        ><img :src="withBase('/jolt.svg')" alt="" width="36" height="36" />Jolt</a
      >
      <nav aria-label="Main">
        <a :href="withBase('/#playground')">Playground</a>
        <a :href="url('guides/what-is-jolt')">Docs</a>
        <a :href="url('guides/style')">Java style</a>
      </nav>
      <VPNavBarSearch />
      <button
        class="icon"
        aria-label="Toggle dark mode"
        :aria-pressed="isDark"
        @click="isDark = !isDark"
      >
        <Icon :name="isDark ? 'sun' : 'moon'" />
      </button>
      <VPSocialLink
        class="icon"
        icon="github"
        link="https://github.com/sargunv/jolt"
        aria-label="GitHub repository"
      />
      <button
        class="icon menu"
        aria-controls="mobile-nav"
        :aria-expanded="open"
        aria-label="Documentation menu"
        @click="open = !open"
      >
        <Icon :name="open ? 'close' : 'menu'" />
      </button>
    </div>
    <nav id="mobile-nav" v-if="open" aria-label="Documentation" @click="open = false">
      <a :href="withBase('/#playground')">Playground</a>
      <a v-for="[title, path] in links" :key="path" :href="url(path)">{{ title }}</a>
    </nav>
  </header>
  <main id="main" tabindex="-1">
    <Home v-if="frontmatter.layout === 'home'" v-model:expanded="expanded" />
    <div v-else-if="page.isNotFound" class="frame missing">
      <h1>Page not found</h1>
      <a :href="url('guides/what-is-jolt')">Browse the documentation</a>
    </div>
    <div v-else class="frame reader">
      <nav class="library" aria-label="Documentation">
        <h2>Documentation</h2>
        <a
          v-for="([title, path], i) in links"
          :key="path"
          :aria-current="i === index ? 'page' : undefined"
          :href="url(path)"
          >{{ title }}</a
        >
        <a class="return" :href="withBase('/#playground')"><Icon name="file" />Open playground</a>
      </nav>
      <article class="vp-doc">
        <Content />
        <nav aria-label="More documentation" class="pager">
          <a v-if="index > 0" :href="url(links[index - 1][1])"
            ><small>Previous</small>{{ links[index - 1][0] }}</a
          >
          <a v-if="index + 1 < links.length" :href="url(links[index + 1][1])"
            ><small>Next</small>{{ links[index + 1][0] }}</a
          >
        </nav>
      </article>
      <nav v-if="page.headers.length" class="outline" aria-label="On this page">
        <h2>On this page</h2>
        <template v-for="heading in page.headers" :key="heading.slug">
          <a :href="heading.link">{{ heading.title }}</a>
          <a v-for="child in heading.children" :key="child.slug" :href="child.link" class="sub">{{
            child.title
          }}</a>
        </template>
      </nav>
    </div>
  </main>
  <footer :inert="expanded" class="frame bottom">
    <a :href="withBase('/')">Jolt</a><a href="https://github.com/sargunv/jolt/releases">Releases</a
    ><a href="https://github.com/sargunv/jolt">GitHub</a>
  </footer>
</template>
