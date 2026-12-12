<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from "vue";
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
  readonly?: boolean;
  errors?: Diagnostic[];
}>();
const emit = defineEmits<{ edit: [source: string] }>();
const container = ref<HTMLDivElement>();
const tabs = new Compartment();
let view: EditorView | undefined;

onMounted(() => {
  view = new EditorView({
    parent: container.value,
    doc: props.text,
    extensions: [
      minimalSetup,
      java(),
      lineNumbers(),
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
          { tag: [tags.keyword, tags.modifier, tags.operatorKeyword], color: "var(--keyword)" },
          { tag: [tags.typeName, tags.className, tags.annotation], color: "var(--type)" },
          { tag: [tags.number, tags.string, tags.bool], color: "var(--literal)" },
          { tag: tags.comment, color: "var(--muted)" },
          { tag: tags.function(tags.variableName), color: "var(--method)" },
        ]),
      ),
    ],
  });
  if (props.errors?.length) view.dispatch(setDiagnostics(view.state, props.errors));
});
watch(
  () => props.text,
  (text) => {
    if (view && view.state.doc.toString() !== text) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } });
    }
  },
);
watch(
  () => props.indent,
  (n) => view?.dispatch({ effects: tabs.reconfigure(EditorState.tabSize.of(n)) }),
);
watch(
  () => props.errors,
  (errors) => {
    if (view) view.dispatch(setDiagnostics(view.state, errors ?? []));
  },
);
onBeforeUnmount(() => view?.destroy());
</script>

<template><div ref="container" class="editor" /></template>
