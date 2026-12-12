<script setup lang="ts">
import bench from "../../bench.json";
const rows = Object.entries(bench.medianSeconds).sort((a, b) => a[1] - b[1]);
const max = Math.max(...rows.map(([, seconds]) => seconds));
const repo = "https://github.com/sargunv/jolt";
</script>

<template>
  <figure class="timings">
    <div class="measurement" v-for="[name, seconds] in rows" :key="name">
      <span>{{ name }}</span>
      <span class="track"
        ><i
          :class="{ native: name.startsWith('jolt') }"
          :style="{ width: (100 * seconds) / max + '%' }"
      /></span>
      <strong>{{ seconds.toFixed(3) }} s</strong>
    </div>
    <figcaption>
      Median time to format and write
      <a :href="'https://github.com/spring-projects/spring-framework/tree/' + bench.revision"
        >Spring Framework</a
      >
      ({{ bench.files.toLocaleString("en-US") }} files, {{ (bench.bytes / 1e6).toFixed(1) }} MB).
      {{ bench.runs }} runs after warmup on {{ bench.machine }}. Lower is faster.
      <a :href="repo + '/blob/' + bench.commit + '/tools/bench.py'">Method</a>
      at {{ bench.commit }}, {{ bench.date }}.
    </figcaption>
  </figure>
</template>
