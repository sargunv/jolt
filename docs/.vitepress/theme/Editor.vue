<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, shallowRef, watch } from "vue";
import Ruler from "./Ruler.vue";
import { minimalSetup } from "codemirror";
import { java } from "@codemirror/lang-java";
import { Compartment, EditorState } from "@codemirror/state";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { EditorView, lineNumbers } from "@codemirror/view";
import { setDiagnostics, type Diagnostic } from "@codemirror/lint";
import { tags } from "@lezer/highlight";

const props = defineProps<{
  text: string;
  indent: number;
  width?: number;
  readonly?: boolean;
  errors?: Diagnostic[];
}>();
const emit = defineEmits<{
  edit: [source: string];
  "update:width": [width: number];
  capacity: [columns: number];
}>();
const container = ref<HTMLDivElement>();
const tabs = new Compartment();

const editor = shallowRef<EditorView>();

onMounted(() => {
  editor.value = new EditorView({
    parent: container.value,
    doc: props.text,
    extensions: [
      minimalSetup,
      java(),
      lineNumbers(),
      props.readonly ? [] : EditorView.lineWrapping,
      tabs.of(EditorState.tabSize.of(props.indent)),
      EditorView.contentAttributes.of({
        "aria-label": props.readonly ? "Formatted Java" : "Java source",
        spellcheck: "false",
      }),
      EditorState.readOnly.of(!!props.readonly),
      EditorView.editable.of(!props.readonly),
      EditorView.updateListener.of((update) => {
        if (!props.readonly && update.docChanged) {
          const source = update.state.doc.toString();
          if (source !== props.text) emit("edit", source);
        }
      }),
      syntaxHighlighting(
        HighlightStyle.define([
          {
            tag: [tags.keyword, tags.modifier, tags.operatorKeyword],
            color: "var(--keyword)",
          },
          {
            tag: [tags.typeName, tags.className, tags.annotation],
            color: "var(--type)",
          },
          {
            tag: [tags.number, tags.string, tags.bool],
            color: "var(--literal)",
          },
          { tag: tags.comment, color: "var(--muted)" },
          { tag: tags.function(tags.variableName), color: "var(--method)" },
        ]),
      ),
    ],
  });
  if (props.errors?.length) editor.value.dispatch(setDiagnostics(editor.value.state, props.errors));
});
watch(
  () => props.text,
  (text) => {
    const view = editor.value;
    if (view && view.state.doc.toString() !== text) {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: text },
      });
    }
  },
);
watch(
  () => props.indent,
  (n) =>
    editor.value?.dispatch({
      effects: tabs.reconfigure(EditorState.tabSize.of(n)),
    }),
);
watch(
  () => props.errors,
  (errors) => {
    const view = editor.value;
    if (view) view.dispatch(setDiagnostics(view.state, errors ?? []));
  },
);
onBeforeUnmount(() => editor.value?.destroy());
</script>

<template>
  <div class="editor">
    <div v-if="width !== undefined" class="ruler-slot">
      <Ruler
        v-if="editor"
        :view="editor"
        @capacity="emit('capacity', $event)"
        :model-value="width"
        @update:model-value="emit('update:width', $event)"
      />
    </div>
    <div ref="container" class="surface" />
  </div>
</template>
