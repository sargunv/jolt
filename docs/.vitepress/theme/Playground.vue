<script setup lang="ts">
import { withBase } from "vitepress";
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
const rules = {
  Streams: ["How member chains break", "member-chains"],
  Records: ["How record components wrap", "records"],
  Javadoc: ["How Javadoc wraps", "doc-comments"],
  Markdown: ["How Markdown wraps", "markdown-doc-comments"],
  Resources: ["How resources wrap", "try"],
};
const example = ref<keyof typeof samples>("Streams");
const source = ref(samples[example.value]);
const options = ref({ ...defaults });
const pane = ref<"Input" | "Output" | "Diff">("Output");
const diff = computed(() => pane.value === "Diff");
const full = defineModel<boolean>("expanded", { required: true });
const busy = ref(true);
const showingBusy = ref(false);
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
const elapsed = computed(() => {
  const t = result.value.elapsed ?? 0;
  return (t < 0.1 ? "<0.1" : t.toFixed(1)) + " ms";
});
const statusMessage = computed(() => {
  if (!result.value.id && busy.value) return "Loading Jolt…";
  if (showingBusy.value) return "Formatting…";
  if (result.value.error)
    return errors.value.length ? "Check the highlighted code" : "Formatter unavailable";
  return "";
});
let id = 0;
let timer: ReturnType<typeof setTimeout>;
let busyTimer: ReturnType<typeof setTimeout>;
let worker: Worker | undefined;
let snippet = false;
let automatic = true;
let capacity = defaults.lineWidth;
function fit(columns: number) {
  capacity = Math.min(defaults.lineWidth, Math.max(24, Math.floor(columns / 4) * 4));
  if (automatic) options.value.lineWidth = capacity;
}
function setWidth(width: number) {
  automatic = false;
  options.value.lineWidth = width;
}
function schedule() {
  const request: Request = {
    id: ++id,
    source: source.value,
    options: { ...options.value },
    snippet,
    diff: diff.value,
  };
  busy.value = true;
  clearTimeout(busyTimer);
  if (result.value.id) {
    busyTimer = setTimeout(() => {
      showingBusy.value = true;
    }, 180);
  }
  clearTimeout(timer);
  timer = setTimeout(
    () => {
      if (!worker) {
        worker = new Worker(new URL("./format.worker.ts", import.meta.url), {
          type: "module",
        });
        worker.onmessage = ({ data }: MessageEvent<Result>) => {
          if (data.id !== id) return;
          snippet = false;
          clearTimeout(busyTimer);
          showingBusy.value = false;
          result.value = data;
          busy.value = false;
          if (data.wrapped) source.value = data.wrapped;
        };
        worker.onerror = () => {
          worker?.terminate();
          worker = undefined;
          clearTimeout(busyTimer);
          showingBusy.value = false;
          result.value = {
            id,
            error: "The formatter could not start. Check your connection and retry.",
          };
          busy.value = false;
        };
      }
      worker.postMessage(request);
    },
    request.source.length < 10000 ? 0 : 55,
  );
}
function load() {
  const shared = readLink(location.hash);
  if (shared) {
    automatic = false;
    snippet = shared.snippet;
    options.value = shared.options;
    source.value = shared.source;
    document.getElementById("playground")?.scrollIntoView();
  } else if (!worker) schedule();
}
function select(name: keyof typeof samples) {
  example.value = name;
  pane.value = "Output";
  snippet = false;
  source.value = samples[example.value];
}
function reset() {
  snippet = false;
  source.value = samples[example.value];
  automatic = true;
  options.value = { ...defaults, lineWidth: capacity };
  pane.value = "Output";
  if (readLink(location.hash)) history.replaceState(history.state, "", location.pathname);
}
function number(e: Event, key: "lineWidth" | "indentWidth") {
  const input = e.target as HTMLInputElement;
  if (input.value && input.validity.valid) {
    if (key === "lineWidth") setWidth(input.valueAsNumber);
    else options.value.indentWidth = input.valueAsNumber;
  } else if (e.type === "blur") input.value = String(options.value[key]);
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
  clearTimeout(busyTimer);
  window.removeEventListener("hashchange", load);
  window.removeEventListener("keydown", escape);
});
</script>

<template>
  <section
    id="playground"
    aria-label="Java playground"
    class="workbench"
    :class="{ full }"
    :data-pane="pane"
  >
    <div class="tools">
      <div class="samples" role="group" aria-label="Java examples">
        <button
          v-for="(_, name) in samples"
          :key="name"
          :aria-pressed="!custom && example === name"
          @click="select(name)"
        >
          {{ name }}
        </button>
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
    <div class="mobile-switch choices" role="group" aria-label="Code view">
      <button
        v-for="name in ['Input', 'Output', 'Diff'] as const"
        :key="name"
        :aria-pressed="pane === name"
        @click="pane = name"
      >
        {{ name }}
      </button>
      <button
        v-if="pane === 'Input'"
        class="soft"
        :disabled="!result.output || !!result.error"
        @click="source = result.output!"
      >
        Use output
      </button>
      <CopyButton v-else :text="result.error ? '' : result.output || ''" />
    </div>
    <div class="settings">
      <label class="setting">
        Line width
        <input
          type="number"
          aria-label="Line width"
          min="1"
          max="65535"
          :value="options.lineWidth"
          @input="number($event, 'lineWidth')"
          @blur="number($event, 'lineWidth')"
        />
      </label>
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
    <div class="panes">
      <section class="pane input">
        <div class="bar">
          <h2>Input</h2>
          <button
            class="soft"
            :disabled="!result.output || !!result.error"
            @click="source = result.output!"
          >
            Use output
          </button>
        </div>
        <div class="source-info">Edit the Java or paste your own.</div>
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
            <button :aria-pressed="!diff" @click="pane = 'Output'">Output</button>
            <button :aria-pressed="diff" @click="pane = 'Diff'">Diff</button>
          </div>
          <CopyButton :text="result.error ? '' : result.output || ''" />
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
          ><Editor
            readonly
            :width="options.lineWidth"
            @update:width="setWidth"
            @capacity="fit"
            :text="result.output?.replace(/\n$/, '') ?? ''"
            :indent="options.indentWidth"
        /></ClientOnly>
      </section>
    </div>
    <div class="readout">
      <a :href="withBase('/guides/style.html#' + (custom ? 'principles' : rules[example][1]))">{{
        custom ? "Java style guide" : rules[example][0]
      }}</a>
      <span class="hint" :class="{ hidden: diff || !!result.error }" :aria-hidden="diff || !!result.error"
        >Drag the ruler to change the line width.</span
      >
      <span role="status" :class="{ issue: result.error }">
        <template v-if="statusMessage">{{ statusMessage }}</template>
        <template v-else
          >Formatted locally in <span class="elapsed">{{ elapsed }}</span></template
        >
      </span>
    </div>
  </section>
</template>
