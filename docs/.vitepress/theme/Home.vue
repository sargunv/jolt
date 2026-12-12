<script setup lang="ts">
import { onMounted, ref } from "vue";
import { withBase } from "vitepress";
import Benchmark from "./Benchmark.vue";
import CopyButton from "./CopyButton.vue";
import Playground from "./Playground.vue";
import bench from "../../bench.json";

const expanded = defineModel<boolean>("expanded", { required: true });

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
    <Playground v-model:expanded="expanded" />
    <div class="after" :inert="expanded">
      <section id="install">
        <h2>Install Jolt</h2>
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
          Add the plugin in a project with a dprint config, then run
          <code>dprint fmt</code>.
          <a :href="withBase('/guides/integrations.html')">Set up dprint</a>.
        </p>
        <p v-else>
          Run <code>jolt fmt --check .</code> to list files that need formatting. Run
          <code>jolt fmt .</code> to write the changes.
          <a :href="withBase('/guides/installation.html')">Installation guide</a>.
        </p>
      </section>
      <section id="performance">
        <h2>Formatting Spring Framework</h2>
        <p>
          Jolt formatted {{ bench.files.toLocaleString("en-US") }} Java files in
          {{ bench.medianSeconds.jolt.toFixed(2) }} seconds.
        </p>
        <Benchmark />
      </section>
    </div>
  </div>
</template>
