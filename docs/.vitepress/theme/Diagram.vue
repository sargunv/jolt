<script setup lang="ts">
defineProps<{ name: "crates" | "pipeline" }>();
</script>

<template>
  <figure class="diagram">
    <svg
      v-if="name === 'crates'"
      viewBox="0 0 580 212"
      role="img"
      aria-label="Crate dependency diagram: jolt_cli and jolt_fmt_dprint depend on jolt_config and jolt_formatter; jolt_config depends on jolt_formatter; jolt_formatter depends on jolt_java_syntax and jolt_syntax; jolt_java_syntax depends on jolt_syntax."
    >
      <defs>
        <marker
          id="jolt-arrow-crates"
          viewBox="0 0 8 8"
          refX="7"
          refY="4"
          markerWidth="6"
          markerHeight="6"
          orient="auto"
        >
          <path d="M0 1 L7 4 L0 7 z" class="arrow-head" />
        </marker>
      </defs>

      <!-- Connectors -->
      <path d="M156 34 H180 V106 H156" class="edge" />
      <path d="M180 34 H202" class="edge" marker-end="url(#jolt-arrow-crates)" />
      <path d="M180 106 H202" class="edge" marker-end="url(#jolt-arrow-crates)" />
      <path d="M278 54 V84" class="edge" marker-end="url(#jolt-arrow-crates)" />
      <path d="M352 106 H398" class="edge" marker-end="url(#jolt-arrow-crates)" />
      <path d="M484 126 V156" class="edge" marker-end="url(#jolt-arrow-crates)" />
      <path d="M278 126 V178 H398" class="edge" marker-end="url(#jolt-arrow-crates)" />

      <!-- Nodes -->
      <g class="node">
        <rect x="8" y="14" width="148" height="40" rx="3" />
        <text x="82" y="34">jolt_cli</text>
      </g>
      <g class="node">
        <rect x="8" y="86" width="148" height="40" rx="3" />
        <text x="82" y="106">jolt_fmt_dprint</text>
      </g>
      <g class="node">
        <rect x="204" y="14" width="148" height="40" rx="3" />
        <text x="278" y="34">jolt_config</text>
      </g>
      <g class="node accent">
        <rect x="204" y="86" width="148" height="40" rx="3" />
        <text x="278" y="106">jolt_formatter</text>
      </g>
      <g class="node">
        <rect x="400" y="86" width="168" height="40" rx="3" />
        <text x="484" y="106">jolt_java_syntax</text>
      </g>
      <g class="node">
        <rect x="400" y="158" width="168" height="40" rx="3" />
        <text x="484" y="178">jolt_syntax</text>
      </g>
    </svg>

    <svg
      v-else
      viewBox="0 0 580 288"
      role="img"
      aria-label="Formatting pipeline: source is lexed into tokens and trivia, parsed and built into a SyntaxTree, analyzed by comment placement and formatter-ignore scan, converted by Formatter::node rules into a Doc arena, and written by the printer in chunks to a Sink."
    >
      <defs>
        <marker
          id="jolt-arrow-pipeline"
          viewBox="0 0 8 8"
          refX="7"
          refY="4"
          markerWidth="6"
          markerHeight="6"
          orient="auto"
        >
          <path d="M0 1 L7 4 L0 7 z" class="arrow-head" />
        </marker>
      </defs>

      <!-- Row 1 connectors -->
      <path d="M94 40 H146" class="edge" marker-end="url(#jolt-arrow-pipeline)" />
      <text x="120" y="31" class="edge-label">lex</text>
      <path d="M292 40 H422" class="edge" marker-end="url(#jolt-arrow-pipeline)" />
      <text x="357" y="31" class="edge-label">parse + build</text>

      <!-- Row 1 -> Row 2 connectors -->
      <path d="M496 58 V76 H172 V92" class="edge" marker-end="url(#jolt-arrow-pipeline)" />
      <path d="M408 76 V92" class="edge" marker-end="url(#jolt-arrow-pipeline)" />

      <!-- Row 2 -> Row 3 connectors -->
      <path d="M172 130 V164" class="edge" marker-end="url(#jolt-arrow-pipeline)" />
      <path d="M408 130 V148 H172" class="edge" />

      <!-- Row 3 connector -->
      <path d="M276 184 H354" class="edge" marker-end="url(#jolt-arrow-pipeline)" />
      <text x="315" y="175" class="edge-label">rules</text>

      <!-- Row 3 -> Row 4 connector -->
      <path d="M434 202 V220 H172 V236" class="edge" marker-end="url(#jolt-arrow-pipeline)" />

      <!-- Row 4 connector -->
      <path d="M276 256 H354" class="edge" marker-end="url(#jolt-arrow-pipeline)" />
      <text x="315" y="247" class="edge-label">chunks</text>

      <!-- Row 1 nodes -->
      <g class="node">
        <rect x="12" y="22" width="82" height="36" rx="3" />
        <text x="53" y="40">source</text>
      </g>
      <g class="node">
        <rect x="148" y="22" width="144" height="36" rx="3" />
        <text x="220" y="40">tokens + trivia</text>
      </g>
      <g class="node accent">
        <rect x="424" y="22" width="144" height="36" rx="3" />
        <text x="496" y="40">SyntaxTree</text>
      </g>

      <!-- Row 2 nodes -->
      <g class="node">
        <rect x="68" y="94" width="208" height="36" rx="3" />
        <text x="172" y="112">comment placement</text>
      </g>
      <g class="node">
        <rect x="304" y="94" width="208" height="36" rx="3" />
        <text x="408" y="112">formatter-ignore scan</text>
      </g>

      <!-- Row 3 nodes -->
      <g class="node">
        <rect x="68" y="166" width="208" height="36" rx="3" />
        <text x="172" y="184">Formatter::node</text>
      </g>
      <g class="node accent">
        <rect x="356" y="166" width="156" height="36" rx="3" />
        <text x="434" y="184">Doc arena</text>
      </g>

      <!-- Row 4 nodes -->
      <g class="node">
        <rect x="68" y="238" width="208" height="36" rx="3" />
        <text x="172" y="256">printer</text>
      </g>
      <g class="node accent">
        <rect x="356" y="238" width="156" height="36" rx="3" />
        <text x="434" y="256">Sink</text>
      </g>
    </svg>
  </figure>
</template>
