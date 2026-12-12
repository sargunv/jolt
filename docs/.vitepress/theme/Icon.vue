<script setup lang="ts">
const paths = {
  copy: "M9 9h12v12H9z M15 6V3H3v12h3",
  check: "m4 12 5 5L20 6",
  share:
    "M9 11 16 7M9 13l7 4M9 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0ZM21 5a3 3 0 1 1-6 0 3 3 0 1 1 6 0ZM21 19a3 3 0 1 1-6 0 3 3 0 1 1 6 0Z",
  reset: "M3 4v6h6M3 10a9 9 0 1 1 2 8",
  sun: "M17 12a5 5 0 1 1-10 0 5 5 0 1 1 10 0ZM12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.4 1.4m11.2 11.2L19 19M5 19l1.4-1.4M17.6 6.4 19 5",
  moon: "M21 13A9 9 0 1 1 11 3a7 7 0 0 0 10 10Z",
  menu: "M3 6h18M3 12h18M3 18h18",
  down: "m6 9 6 6 6-6",
  file: "M5 3h9l5 5v13H5zM14 3v6h5M9 13h6M9 17h4",
  local: "M6 10h12v11H6zM8 10V7a4 4 0 0 1 8 0v3M12 14v3",
  expand: "M4 10V4h6m4 0h6v6m0 4v6h-6m-4 0H4v-6",
  close: "m5 5 14 14M19 5 5 19",
  download: "M12 3v12m-5-5 5 5 5-5M4 15v5h16v-5",
};
defineProps<{ name: keyof typeof paths }>();
</script>

<template>
  <svg
    width="18"
    height="18"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="1.9"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
  >
    <path :d="paths[name]" />
  </svg>
</template>
