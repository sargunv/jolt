//! Contiguous batches preserve input order for output and diagnostics.
use std::thread;

pub(super) fn map<'a, T: Sync, U: Send, E: Send>(
    items: &'a [T],
    min_work: usize,
    cost: impl Fn(&T) -> usize,
    map: impl Fn(&'a T) -> Result<U, E> + Sync,
) -> Result<Vec<U>, E> {
    let apply = |chunk: &'a [T]| chunk.iter().map(&map).collect();
    match partition(items, min_work, cost) {
        Some(batches) => run(batches, apply),
        None => apply(items),
    }
}

/// Split near the mean remaining cost, reserving an item for every
/// subsequent worker. Two linear passes, even if one item dominates.
/// Return None when there is too little work to amortize thread startup.
pub(super) fn partition<T>(
    mut items: &[T],
    min_work: usize,
    cost: impl Fn(&T) -> usize,
) -> Option<impl Iterator<Item = &[T]>> {
    let mut remaining = items.iter().map(&cost).sum::<usize>();
    if items.len() < 2 || remaining < 2 * min_work {
        return None;
    }
    let workers = (remaining / min_work)
        .min(items.len())
        .min(8)
        .min(thread::available_parallelism().map_or(1, usize::from));
    if workers == 1 {
        return None;
    }
    Some((1..=workers).rev().map(move |workers| {
        if workers == 1 {
            return items;
        }
        let target = remaining.div_ceil(workers);
        let mut weight = 0;
        let mut count = 0;
        for item in &items[..=items.len() - workers] {
            let next = cost(item);
            if count != 0 && weight + next / 2 >= target {
                break;
            }
            weight += next;
            count += 1;
        }
        remaining -= weight;
        let (batch, rest) = items.split_at(count);
        items = rest;
        batch
    }))
}

/// Run the first batch locally. If a worker cannot be started, process
/// its batch in the calling thread at its normal position in the join.
pub(super) fn run<'a, T: Sync + 'a, U: Send, E: Send>(
    mut batches: impl Iterator<Item = &'a [T]>,
    run: impl Fn(&'a [T]) -> Result<Vec<U>, E> + Sync,
) -> Result<Vec<U>, E> {
    thread::scope(|scope| {
        let first = batches.next().expect("parallel partition is nonempty");
        let mut total = first.len();
        let jobs: Vec<_> = batches
            .map(|chunk| {
                total += chunk.len();
                let run = &run;
                thread::Builder::new()
                    .spawn_scoped(scope, move || run(chunk))
                    .map_err(|_| chunk)
            })
            .collect();
        let mut results = Vec::with_capacity(total);
        results.extend(run(first)?);
        for job in jobs {
            results.extend(match job {
                Ok(handle) => handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                Err(chunk) => run(chunk),
            }?);
        }
        Ok(results)
    })
}
