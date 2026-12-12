# What is Jolt?

Jolt formats Java in your editor, in a pre-commit hook or in CI. It ships as a
native executable and as a [dprint plugin](./integrations). Neither needs a JVM.
The [playground](/#playground) runs the plugin in a web worker on your device.
Drag the ruler above the output to change the line width. The demo starts with
up to 80 columns to fit your screen. Shared links keep your code and settings in
the URL fragment.

## Try it on a project

[Install the CLI](./installation) and run a check from your project root.

```sh
jolt fmt --check .
```

Jolt lists files that would change. Run `jolt fmt .` to write them, then review
the diff. If a file has syntax errors, Jolt reports their locations and leaves
that file alone.

## Choose a style

Jolt makes most layout decisions for you. It sorts imports, adds braces to
control flow and reflows Javadoc and Markdown comments. Browse the
[Java style guide](./style) and open its examples in the playground to see how
they wrap at different widths.

[Configuration](./configuration) covers three formatting options. The defaults
are 80 columns and two spaces per level. You can change either width or switch
to tabs.

## Performance

<Benchmark />

To reproduce the comparison, run `mise run bench --compare` in a checkout of
Jolt. Each formatter writes a fresh copy of the same sources. Timing includes
startup, file access and formatting. It excludes copying the sources. The native
build uses profile-guided optimization. The dprint measurement disables
incremental formatting and its second pass to check stability.

For the in-memory cost of parsing, laying out and printing Java, run
`mise run bench:engine`. It measures time and heap allocations separately. It
repeats both measurements with doc comments turned into ordinary comments in
memory. The difference estimates the cost of handling documentation, including
comment placement, wrapping and printing.

The [formatter design](/internals/formatter) explains how Jolt limits the work
it does to fit a line and checks that its output preserves the input.
