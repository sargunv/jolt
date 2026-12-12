<script setup lang="ts">
import { computed } from "vue";
const props = defineProps<{ width: number }>();
const reach = computed(() => Math.min(44, Math.max(-32, props.width - 80)));
</script>

<template>
  <svg viewBox="0 0 440 230" class="sculpture" aria-hidden="true">
    <defs>
      <linearGradient id="porcelain" x1="0" y1="0" x2=".4" y2="1">
        <stop stop-color="#b1a5ff" />
        <stop offset=".55" stop-color="#8464fd" />
        <stop offset="1" stop-color="#6948e4" />
      </linearGradient>
      <linearGradient id="side" x2=".1" y2="1">
        <stop stop-color="#5133c1" />
        <stop offset=".65" stop-color="#392288" />
        <stop offset="1" stop-color="#4323b1" />
      </linearGradient>
      <linearGradient id="jade" x2="0" y2="1">
        <stop stop-color="#a7fce0" />
        <stop offset="1" stop-color="#54d8bd" />
      </linearGradient>
      <path
        id="brace"
        d="M75 0h-17C30 0 23 12 23 35v18c0 13-3 17-19 17H0v24h4c16 0 19 4 19 17v18c0 23 7 35 35 35h17v-25H62c-9 0-11-2-11-12v-20c0-15-5-22-17-25 12-3 17-10 17-25V37c0-10 2-12 11-12h13Z"
      />
      <g id="pair">
        <use href="#brace" />
        <use href="#brace" transform="translate(356 0) scale(-1 1)" />
      </g>
    </defs>
    <g transform="translate(58 48) skewX(-13) rotate(-6 178 82)">
      <use
        v-for="i in 15"
        :key="i"
        href="#pair"
        fill="url(#side)"
        :transform="'translate(' + (16 - i) * 0.86 + ' ' + (16 - i) * 0.82 + ')'"
      />
      <use href="#pair" stroke="#b6acff" stroke-width="1.5" fill="url(#porcelain)" />
      <g
        v-for="([x, y, w, accent], i) in [
          [94, 12, 75, 0],
          [180, 12, 48, 1],
          [121, 44, 60, 1],
          [191, 44, 54 + reach, 0],
          [148, 76, 76 + reach, 0],
          [121, 108, 51, 0],
          [183, 108, 61 + reach, 1],
          [94, 140, 52, 0],
        ]"
        :key="'line' + i"
      >
        <g
          v-for="d in 9"
          :key="d"
          :transform="'translate(' + (9 - d) * 0.86 + ' ' + (9 - d) * 0.82 + ')'"
        >
          <rect
            :x="x"
            :y="y"
            :width="w"
            height="14"
            rx="4"
            :fill="
              d === 9 ? (accent ? 'url(#jade)' : 'url(#porcelain)') : accent ? '#248c82' : '#4630a8'
            "
          />
        </g>
      </g>
    </g>
  </svg>
</template>
