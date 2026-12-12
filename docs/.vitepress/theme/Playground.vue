<script setup lang="ts">
import { computed, defineAsyncComponent, onBeforeUnmount, onMounted, ref, watch } from "vue";
import {
  defaults,
  diagnostics,
  permalink,
  readLink,
  samples,
  type Request,
  type Result,
} from "./playground";
import Icon from "./Icon.vue";
import CopyButton from "./CopyButton.vue";

const Editor = defineAsyncComponent(() => import("./Editor.vue"));
const emit = defineEmits<{ width: [width: number] }>();
const example = ref<keyof typeof samples>("Stream pipeline");
const source = ref(samples[example.value]);
const options = ref({ ...defaults });
const diff = ref(false);
const full = defineModel<boolean>("expanded", { required: true });
const busy = ref(true);
const result = ref<Result>({ id: 0 });
const errors = computed(() =>
  !busy.value && result.value.error ? diagnostics(source.value, result.value.error) : [],
);
const share = computed(() =>
  typeof window === "undefined"
    ? ""
    : location.origin + location.pathname + permalink(source.value, options.value),
);
const custom = computed(() => source.value !== samples[example.value]);
const status = computed(() => {
  if (busy.value) return result.value.id ? "Formatting…" : "Loading Jolt…";
  if (result.value.error)
    return errors.value.length ? "Check the highlighted code" : "Formatter unavailable";
  const t = result.value.elapsed ?? 0;
  return "Formatted in " + (t < 0.1 ? "<0.1" : t.toFixed(1)) + " ms";
});
let id = 0;
let timer: ReturnType<typeof setTimeout>;
let worker: Worker | undefined;
let snippet = false;
function schedule() {
  emit("width", options.value.lineWidth);
  const request: Request = {
    id: ++id,
    source: source.value,
    options: { ...options.value },
    snippet,
    diff: diff.value,
  };
  busy.value = true;
  clearTimeout(timer);
  timer = setTimeout(() => {
    if (!worker) {
      worker = new Worker(new URL("./format.worker.ts", import.meta.url), { type: "module" });
      worker.onmessage = ({ data }: MessageEvent<Result>) => {
        if (data.id !== id) return;
        snippet = false;
        result.value = data;
        busy.value = false;
        if (data.wrapped) source.value = data.wrapped;
      };
      worker.onerror = () => {
        worker?.terminate();
        worker = undefined;
        result.value = {
          id,
          error: "The formatter could not start. Check your connection and retry.",
        };
        busy.value = false;
      };
    }
    worker.postMessage(request);
  }, 55);
}
function load() {
  const shared = readLink(location.hash);
  if (shared) {
    snippet = shared.snippet;
    options.value = shared.options;
    source.value = shared.source;
    document.getElementById("playground")?.scrollIntoView();
  } else if (!worker) schedule();
}
function select(e: Event) {
  example.value = (e.target as HTMLSelectElement).value as keyof typeof samples;
  snippet = false;
  source.value = samples[example.value];
}
function reset() {
  snippet = false;
  source.value = samples[example.value];
  options.value = { ...defaults };
  diff.value = false;
  if (readLink(location.hash)) history.replaceState(history.state, "", location.pathname);
}
function number(e: Event, key: "lineWidth" | "indentWidth") {
  const input = e.target as HTMLInputElement;
  if (input.value && input.validity.valid) options.value[key] = input.valueAsNumber;
  else if (e.type === "blur") input.value = String(options.value[key]);
}
function escape(e: KeyboardEvent) {
  if (e.key === "Escape") full.value = false;
}
onMounted(() => {
  load();
  window.addEventListener("hashchange", load);
  window.addEventListener("keydown", escape);
});
watch([source, options, diff], schedule, { deep: true });
onBeforeUnmount(() => {
  worker?.terminate();
  clearTimeout(timer);
  window.removeEventListener("hashchange", load);
  window.removeEventListener("keydown", escape);
});
</script>

<template>
  <section id="playground" aria-label="Java playground" class="workbench" :class="{ full }">
    <div class="tools">
      <label class="samples">
        <Icon name="file" />
        <select aria-label="Example" :value="custom ? '' : example" @change="select">
          <option v-if="custom" disabled value="">Custom Java</option>
          <option v-for="(_, name) in samples" :key="name">{{ name }}</option>
        </select>
        <Icon name="down" />
      </label>
      <div class="settings">
        <div class="setting">
          Width
          <input
            type="range"
            min="30"
            max="140"
            aria-label="Adjust line width"
            v-model.number="options.lineWidth"
          />
          <input
            type="number"
            aria-label="Line width"
            min="1"
            max="65535"
            :value="options.lineWidth"
            @input="number($event, 'lineWidth')"
            @blur="number($event, 'lineWidth')"
          />
        </div>
        <label class="setting"
          >Indent
          <input
            type="number"
            aria-label="Indent width"
            min="1"
            max="255"
            :value="options.indentWidth"
            @input="number($event, 'indentWidth')"
            @blur="number($event, 'indentWidth')"
          />
        </label>
        <select aria-label="Indent style" v-model="options.useTabs">
          <option :value="false">Spaces</option>
          <option :value="true">Tabs</option>
        </select>
      </div>
      <div class="utilities">
        <button
          class="icon"
          aria-label="Reset example and options"
          title="Reset example and options"
          @click="reset"
        >
          <Icon name="reset" />
        </button>
        <CopyButton :text="share" share label="Share" />
        <button
          class="icon"
          :aria-label="full ? 'Exit full screen' : 'Full screen'"
          :title="full ? 'Exit full screen' : 'Full screen'"
          @click="full = !full"
        >
          <Icon :name="full ? 'close' : 'expand'" />
        </button>
      </div>
    </div>
    <div class="panes">
      <section class="pane input">
        <div class="bar">
          <h2>Input</h2>
          <button class="soft" :disabled="busy || !result.output" @click="source = result.output!">
            Use output
          </button>
        </div>
        <ClientOnly
          ><Editor
            :text="source"
            :indent="options.indentWidth"
            :errors="errors"
            @edit="
              snippet = false;
              source = $event;
            "
        /></ClientOnly>
      </section>
      <section class="pane output" :aria-busy="busy">
        <div class="bar">
          <div class="choices" role="group" aria-label="Output view">
            <button :aria-pressed="!diff" @click="diff = false">Output</button>
            <button :aria-pressed="diff" @click="diff = true">Diff</button>
          </div>
          <CopyButton :text="busy ? '' : result.output || ''" />
        </div>
        <div v-if="result.error" role="alert" class="problem">
          <p v-if="errors.length">Fix the syntax to see formatted code.</p>
          <pre>{{ result.error }}</pre>
          <button v-if="!errors.length" class="soft" @click="schedule">Retry</button>
        </div>
        <div v-else-if="diff" class="patch" tabindex="0">
          <p v-if="source === result.output">Already formatted.</p>
          <p v-else-if="!result.changes && !busy">
            This diff is too large. Switch to Output to see the formatted code.
          </p>
          <pre
            v-else
          ><span v-for="(part,i) in result.changes" :key="i" :class="{ added:part.added, removed:part.removed }">{{part.value.replace(/^(.+)$/gm, (part.added ? '+ ' : part.removed ? '− ' : '  ') + '$1')}}</span></pre>
        </div>
        <ClientOnly v-else
          ><Editor readonly :text="result.output ?? ''" :indent="options.indentWidth"
        /></ClientOnly>
      </section>
    </div>
    <div class="readout">
      <span><Icon name="local" />Runs in your browser</span>
      <span role="status" :class="{ issue: result.error }">{{ status }}</span>
    </div>
  </section>
</template>
