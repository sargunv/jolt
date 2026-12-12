<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import type { EditorView } from "@codemirror/view";

const props = defineProps<{ view: EditorView }>();
const width = defineModel<number>({ required: true });
const emit = defineEmits<{ capacity: [columns: number] }>();
const scale = ref<HTMLElement>();
const sample = ref<HTMLElement>();
const origin = ref(0);
const cell = ref(0);
const extent = ref(0);
const margin = computed(() => origin.value + cell.value * width.value);
const ticks = computed(() => {
  const labels = [];
  if (cell.value > 0) {
    const first = Math.max(1, Math.ceil(-origin.value / (10 * cell.value)));
    const last = Math.floor((extent.value - origin.value - 8) / (10 * cell.value));
    const marker = Math.max(20, Math.min(margin.value, extent.value - 20));
    for (let i = first; i <= last; i++) {
      if (Math.abs(origin.value + 10 * i * cell.value - marker) > 30) labels.push(i * 10);
    }
  }
  return labels;
});

// Measure the code, including the line number gutter, after CodeMirror has
// laid it out. A large file or a change of font can move column zero.
function measure() {
  const { contentDOM } = props.view;
  if (!scale.value || !sample.value || !contentDOM.offsetWidth) return;
  const bounds = scale.value.getBoundingClientRect();
  origin.value = contentDOM.getBoundingClientRect().left - bounds.left;
  extent.value = bounds.width;
  cell.value = sample.value.getBoundingClientRect().width / 100;
  const gutter = origin.value + props.view.scrollDOM.scrollLeft;
  // Leave enough space to grab the marker at the right edge.
  if (cell.value) emit("capacity", Math.floor((extent.value - gutter - 24) / cell.value));
}
const observer = new ResizeObserver(measure);
onMounted(() => {
  observer.observe(props.view.contentDOM);
  observer.observe(scale.value!);
  observer.observe(sample.value!);
  props.view.scrollDOM.addEventListener("scroll", measure);
  document.fonts.ready.then(measure);
});
onBeforeUnmount(() => {
  observer.disconnect();
  props.view.scrollDOM.removeEventListener("scroll", measure);
});

function point(event: PointerEvent) {
  if (!cell.value || !scale.value) return;
  const { pointerId } = event;
  if (event.type === "pointerdown" && event.button === 0) {
    scale.value.setPointerCapture(pointerId);
    scale.value.focus({ preventScroll: true });
  }
  if (!scale.value.hasPointerCapture(pointerId)) return;
  const x = event.clientX - scale.value.getBoundingClientRect().left - origin.value;
  width.value = Math.max(1, Math.min(65535, Math.round(x / cell.value)));
}
function adjust(event: KeyboardEvent) {
  const step = event.shiftKey ? 10 : 1;
  const keys: Record<string, number> = {
    ArrowLeft: -step,
    ArrowRight: step,
    ArrowUp: step,
    ArrowDown: -step,
    PageDown: -10,
    PageUp: 10,
    Home: 1 - width.value,
    End: 65535 - width.value,
  };
  if (!Object.hasOwn(keys, event.key)) return;
  event.preventDefault();
  width.value = Math.max(1, Math.min(65535, width.value + keys[event.key]));
}
</script>

<template>
  <div
    class="ruler"
    :style="{
      '--origin': origin + 'px',
      '--cell': cell + 'px',
      '--margin': margin + 'px',
    }"
  >
    <div
      ref="scale"
      class="scale"
      role="slider"
      tabindex="0"
      aria-label="Adjust line width"
      aria-valuemin="1"
      aria-valuemax="65535"
      :aria-valuenow="width"
      :aria-valuetext="width + ' columns'"
      title="Drag to set the line width, or use the arrow keys"
      @pointerdown="point"
      @pointermove="point"
      @keydown="adjust"
    >
      <i ref="sample" aria-hidden="true" />
      <div v-if="cell" class="ticks">
        <span v-for="n in ticks" :key="n" :style="{ left: n * cell + 'px' }">{{ n }}</span>
      </div>
      <strong v-if="cell"
        >{{ margin < 0 ? "‹ " : "" }}{{ width }}{{ margin > extent ? " ›" : "" }}</strong
      >
    </div>
  </div>
</template>
