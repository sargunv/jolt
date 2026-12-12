<script setup lang="ts">
import { onMounted, ref } from "vue";
import { withBase } from "vitepress";
import Benchmark from "./Benchmark.vue";
import CopyButton from "./CopyButton.vue";
import Sculpture from "./Sculpture.vue";
import Playground from "./Playground.vue";
import Icon from "./Icon.vue";
import { defaults } from "./playground";

const expanded = defineModel<boolean>("expanded", { required: true });
const width = ref(defaults.lineWidth);
const methods = {
  "macOS / Linux": "curl -fsSL https://sargunv.github.io/jolt/install.sh | sh",
  Windows:
    'powershell -ExecutionPolicy Bypass -c "irm https://github.com/sargunv/jolt/releases/latest/download/jolt_cli-installer.ps1 | iex"',
  mise: "mise use github:sargunv/jolt",
  dprint: "dprint add sargunv/jolt",
};
const method = ref<keyof typeof methods>("macOS / Linux");
onMounted(() => {
  if (navigator.userAgent.includes("Windows")) method.value = "Windows";
});
</script>

<template>
  <div class="frame home">
    <section class="intro" :inert="expanded">
      <div>
        <h1>Java, formatted.</h1>
        <p>
          A fast, opinionated Java formatter in Rust.<br />One native binary or a dprint plugin. No
          JVM required.
        </p>
        <div class="actions">
          <a class="primary" href="#install"><Icon name="download" />Install Jolt</a>
          <a class="guide" :href="withBase('/guides/style.html')">Explore the style</a>
        </div>
      </div>
      <Sculpture :width="width" />
    </section>
    <Playground v-model:expanded="expanded" @width="width = $event" />
    <div class="after" :inert="expanded">
      <section id="install">
        <h2>Get started</h2>
        <div class="choices" role="group" aria-label="Installation method">
          <button
            v-for="(_, name) in methods"
            :key="name"
            :aria-pressed="method === name"
            @click="method = name"
          >
            {{ name }}
          </button>
        </div>
        <div class="example">
          <code>{{ methods[method] }}</code
          ><CopyButton :text="methods[method]" />
        </div>
        <p v-if="method === 'dprint'">
          Add the plugin in a project with a dprint config, then run <code>dprint fmt</code>.
          <a :href="withBase('/guides/integrations.html')">Set up dprint</a>.
        </p>
        <p v-else>
          Check your project with <code>jolt fmt --check .</code> and apply changes with
          <code>jolt fmt .</code>
          <a :href="withBase('/guides/installation.html')">Installation guide</a>
        </p>
      </section>
      <section id="performance">
        <h2>Formatting Spring</h2>
        <Benchmark />
      </section>
    </div>
  </div>
</template>
