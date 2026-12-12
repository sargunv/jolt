//! Single-threaded engine cost on a directory of Java files. Keep allocation
//! instrumentation out of timing builds, since it replaces the allocator.

use std::hint::black_box;
use std::path::PathBuf;

use jolt_test_support::{collect_java_files, read_to_string, workspace_root};

fn main() {
    let root = std::env::args_os().nth(1).map_or_else(
        || {
            workspace_root(env!("CARGO_MANIFEST_DIR"))
                .join("tools/import/.imports/spring-framework")
        },
        PathBuf::from,
    );
    let files = collect_java_files(&root);
    let sources: Vec<_> = files.iter().map(|path| read_to_string(path)).collect();
    println!(
        "{} files, {} bytes",
        files.len(),
        sources.iter().map(String::len).sum::<usize>()
    );
    measure(&sources);
}

fn format(source: &str) {
    let parse = jolt_java_syntax::parse(source);
    assert!(parse.diagnostics().is_empty(), "{:?}", parse.diagnostics());
    let mut output = String::with_capacity(source.len());
    assert!(
        jolt_formatter::format_parsed(
            &parse,
            &jolt_formatter::FormatOptions::default(),
            &mut output
        )
        .is_continue()
    );
    black_box(output);
}

#[cfg(feature = "count-allocations")]
fn measure(sources: &[String]) {
    let stats = allocation_counter::measure(|| {
        for source in sources {
            format(source);
        }
    });
    println!(
        "{} allocations, {} bytes allocated, {} bytes peak live heap",
        stats.count_total, stats.bytes_total, stats.bytes_max
    );
}

#[cfg(not(feature = "count-allocations"))]
fn measure(sources: &[String]) {
    use std::time::{Duration, Instant};

    let mut samples = Vec::with_capacity(sources.len());
    let mut runs = [Duration::ZERO; 7];
    for source in sources {
        format(source);
    }
    for total in &mut runs {
        samples.clear();
        for source in sources {
            let start = Instant::now();
            format(source);
            samples.push(start.elapsed());
        }
        *total = samples.iter().sum();
    }
    runs.sort_unstable();
    samples.sort_unstable();
    println!("Median of 7 runs: {:?}", runs[runs.len() / 2]);
    println!(
        "Last run per file: p50 {:?}, p95 {:?}, p99 {:?}",
        samples[samples.len() / 2],
        samples[samples.len() * 95 / 100],
        samples[samples.len() * 99 / 100]
    );
}
