<script setup lang="ts">
import { ref, onBeforeUnmount } from "vue";
import Icon from "./Icon.vue";
const props = defineProps<{ text: string; share?: boolean; label?: string }>();
const status = ref("");
let timer: ReturnType<typeof setTimeout>;
async function copy() {
  try {
    await navigator.clipboard.writeText(props.text);
    status.value = "Copied";
  } catch {
    status.value = "Copy blocked";
  }
  clearTimeout(timer);
  timer = setTimeout(() => {
    status.value = "";
  }, 2200);
}
onBeforeUnmount(() => clearTimeout(timer));
</script>

<template>
  <button
    class="soft"
    :disabled="!text"
    @click="copy"
    aria-live="polite"
    :title="share ? 'Copy a link containing your source and settings' : 'Copy to clipboard'"
  >
    <Icon :name="status === 'Copied' ? 'check' : share ? 'share' : 'copy'" /><span
      class="copy-label"
      ><span aria-hidden="true">{{ label || "Copy" }}</span
      ><span aria-hidden="true">Copied</span
      ><span class="current">{{ status || label || "Copy" }}</span></span
    >
  </button>
</template>
