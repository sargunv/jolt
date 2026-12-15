<script setup lang="ts">
import { computed, defineAsyncComponent, ref, watch } from "vue";
import { Content, onContentUpdated, useData, withBase } from "vitepress";
import { VPNavBarSearch, VPSocialLink } from "vitepress/theme-without-fonts";
import Icon from "./Icon.vue";
import { permalink } from "./playground";

const Home = defineAsyncComponent(() => import("./Home.vue"));
const { page, frontmatter, isDark } = useData();
const sections = [
  {
    title: "Using Jolt",
    links: [
      ["Installation", "guides/installation"],
      ["Usage", "guides/usage"],
      ["Configuration", "guides/configuration"],
      ["Integrations", "guides/integrations"],
      ["Java style", "guides/style"],
      ["CLI reference", "reference/cli"],
    ],
  },
  {
    title: "Maintainers",
    links: [
      ["Development setup", "maintainers/development"],
      ["How Jolt works", "maintainers/how-it-works"],
      ["Testing and verification", "maintainers/testing"],
    ],
  },
] as const;
const currentSection = computed(() =>
  sections.find((section) =>
    section.links.some(([, path]) => page.value.relativePath === path + ".md"),
  ),
);
const index = computed(() =>
  currentSection.value
    ? currentSection.value.links.findIndex(([, path]) => page.value.relativePath === path + ".md")
    : -1,
);
const isMaintainerPage = computed(() => page.value.relativePath.startsWith("maintainers/"));
const isUserDocPage = computed(
  () =>
    !home.value &&
    !page.value.isNotFound &&
    !isMaintainerPage.value &&
    page.value.relativePath !== "guides/style.md",
);
const home = computed(() => frontmatter.value.layout === "home");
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
      <a :href="withBase('/')" class="wordmark" aria-label="Jolt">
        <svg viewBox="0 0 121 50" aria-hidden="true">
          <g fill="currentColor" transform="translate(10 0) skewX(-12)">
            <path d="M8 4h31v10h-6v19c0 11-7 16-18 16S-2 43-2 32v-3h12v3q0 7 5 7t5-7V14H8z" />
            <path
              fill-rule="evenodd"
              d="M54 13c11 0 18 7 18 18s-7 18-18 18-18-7-18-18 7-18 18-18m0 9c-4 0-6 3-6 9s2 9 6 9 6-3 6-9-2-9-6-9"
            />
            <path d="M75 2h12v46H75zM95 5h12v9h9v9h-9v12q0 5 8 3v10q-20 4-20-10V23h-5v-9h5z" />
          </g>
          <path fill="var(--marker)" d="M5 4h12l-2 10-7 6-5-6z" />
        </svg>
      </a>
      <div class="identity" v-if="home">
        <h1>Java formatter</h1>
        <p>Native CLI or dprint plugin. No JVM required.</p>
      </div>
      <nav aria-label="Main">
        <a v-if="home" href="#install">Install</a>
        <a v-else :href="withBase('/#playground')">Playground</a>
        <a
          :href="url('guides/style')"
          :aria-current="page.relativePath === 'guides/style.md' ? 'page' : undefined"
          >Java style</a
        >
        <a
          :href="url('guides/installation')"
          :aria-current="isUserDocPage ? 'page' : undefined"
          >Docs</a
        >
        <a
          :href="url('maintainers/development')"
          :aria-current="isMaintainerPage ? 'page' : undefined"
          >Maintainers</a
        >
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
      <template v-for="section in sections" :key="section.title">
        <h2>{{ section.title }}</h2>
        <a v-for="[title, path] in section.links" :key="path" :href="url(path)">{{ title }}</a>
      </template>
    </nav>
  </header>
  <main id="main" tabindex="-1">
    <Home v-if="home" v-model:expanded="expanded" />
    <div v-else-if="page.isNotFound" class="frame missing">
      <h1>Page not found</h1>
      <a :href="url('guides/installation')">Browse the documentation</a>
    </div>
    <div v-else class="frame reader">
      <nav class="library" aria-label="Documentation">
        <template v-for="section in sections" :key="section.title">
          <h2>{{ section.title }}</h2>
          <a
            v-for="[title, path] in section.links"
            :key="path"
            :aria-current="page.relativePath === path + '.md' ? 'page' : undefined"
            :href="url(path)"
            >{{ title }}</a
          >
        </template>
        <a class="return" :href="withBase('/#playground')"><Icon name="file" />Open playground</a>
      </nav>
      <article class="vp-doc">
        <Content />
        <nav v-if="currentSection" aria-label="More documentation" class="pager">
          <a v-if="index > 0" :href="url(currentSection.links[index - 1][1])"
            ><small>Previous</small>{{ currentSection.links[index - 1][0] }}</a
          >
          <a
            v-if="index >= 0 && index + 1 < currentSection.links.length"
            :href="url(currentSection.links[index + 1][1])"
            ><small>Next</small>{{ currentSection.links[index + 1][0] }}</a
          >
        </nav>
      </article>
      <nav v-if="page.headers.length" class="outline" aria-label="On this page">
        <h2>On this page</h2>
        <template v-for="heading in page.headers" :key="heading.slug">
          <a :href="heading.link">{{ heading.title }}</a>
        </template>
      </nav>
    </div>
  </main>
  <footer :inert="expanded" class="frame bottom">
    <a :href="withBase('/')">Jolt</a><a href="https://github.com/sargunv/jolt/releases">Releases</a
    ><a href="https://github.com/sargunv/jolt">GitHub</a>
  </footer>
</template>
