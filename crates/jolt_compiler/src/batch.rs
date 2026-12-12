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
        Some(batches) => run(batches, |batch| apply(batch)),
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

/// Batches can own disjoint mutable slices. An empty result slot after
/// joining means spawning that worker failed. Retry locally in source order.
pub(super) fn run<T: Send, U: Send, E: Send>(
    batches: impl IntoIterator<Item = T>,
    run: impl Fn(&mut T) -> Result<Vec<U>, E> + Sync,
) -> Result<Vec<U>, E> {
    let mut jobs: Vec<_> = batches.into_iter().map(|batch| (batch, None)).collect();
    thread::scope(|scope| {
        let (first, rest) = jobs
            .split_first_mut()
            .expect("parallel partition is nonempty");
        for (batch, result) in rest {
            let _ = thread::Builder::new().spawn_scoped(scope, || *result = Some(run(batch)));
        }
        first.1 = Some(run(&mut first.0));
    });
    let len = jobs
        .iter()
        .filter_map(|(_, result)| result.as_ref()?.as_ref().ok())
        .map(Vec::len)
        .sum();
    let mut results = Vec::with_capacity(len);
    for (mut batch, result) in jobs {
        results.extend(result.unwrap_or_else(|| run(&mut batch))?);
    }
    Ok(results)
}
