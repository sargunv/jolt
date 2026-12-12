//! Record pattern reduction (JLS §14.11.1.1). Exhaustiveness applies to
//! the whole set of labels. Dominance still compares individual patterns.
use super::{Component, Coverage, HashMap, Node, Required, Restriction, Result, Symbols, Ty};
use crate::unsupported;

const LIMIT: usize = 65_536;

impl Coverage {
    pub(super) fn dominates(
        &self,
        symbols: &mut Symbols<'_>,
        ty: &Ty,
        fields: Option<&[Component]>,
        at: Node<'_>,
        comparisons: &mut usize,
    ) -> Result<bool> {
        if self.covers(symbols, ty, at)? {
            return Ok(true);
        }
        let Some(fields) = fields else {
            return Ok(false);
        };
        if self.records.contains(ty.class_name().at(at)?) {
            return Ok(true);
        }
        if let Some(earlier) = self.partial.get(ty) {
            for previous in earlier {
                if dominates(symbols, previous, fields, at, comparisons)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn exhaustive(
        &mut self,
        symbols: &mut Symbols<'_>,
        selector: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        let mut check = Reduction {
            symbols,
            at,
            remaining: LIMIT,
        };
        for (record, rows) in &self.partial {
            let name = record.class_name().at(at)?;
            if !self.records.contains(name) && check.record(rows.iter().map(Vec::as_slice))? {
                self.records.insert(name.to_owned());
            }
        }
        self.covers_permitted(symbols, selector, at)
    }
}

/// A record pattern dominates another only if every corresponding
/// component dominates, recursively (§14.30.3). Bound pairwise checks
/// across all labels, including guarded labels which add no coverage.
fn dominates(
    symbols: &mut Symbols<'_>,
    previous: &[Component],
    fields: &[Component],
    at: Node<'_>,
    comparisons: &mut usize,
) -> Result<bool> {
    use Restriction::{Any, Record, Type};
    for (left, right) in previous.iter().zip(fields) {
        *comparisons += 1;
        if *comparisons > LIMIT {
            return Err(unsupported(at, "complex record pattern dominance"));
        }
        let covered = match (&left.restriction, &right.restriction) {
            (Any, _) => true,
            (Type(outer), Type(inner) | Record(inner, _)) => {
                symbols.widening(inner, outer, at, false)?
            }
            (Record(a, xs), Record(b, ys)) if a == b => {
                dominates(symbols, xs, ys, at, comparisons)?
            }
            _ => false,
        };
        if !covered {
            return Ok(false);
        }
    }
    Ok(true)
}

struct Reduction<'a, 'p, 's> {
    symbols: &'a mut Symbols<'p>,
    at: Node<'s>,
    remaining: usize,
}

impl Reduction<'_, '_, '_> {
    /// Rows can combine only when all other components agree. Each successful
    /// reduction removes a restriction. Charge the sibling comparisons to a
    /// shared budget across nested records, without expanding a product of
    /// possible component types.
    fn record<'a>(&mut self, rows: impl Iterator<Item = &'a [Component]>) -> Result<bool> {
        let mut rows: Vec<Vec<_>> = rows
            .map(|row| {
                row.iter()
                    .map(|c| (c.restriction != Restriction::Any).then_some(c))
                    .collect()
            })
            .collect();
        let width = rows[0].len();
        if rows.iter().any(|row| row.iter().all(Option::is_none)) {
            return Ok(true);
        }
        loop {
            let mut changed = false;
            for column in 0..width {
                self.remaining = self
                    .remaining
                    .checked_sub(rows.len() * width)
                    .ok_or_else(|| unsupported(self.at, "complex record pattern coverage"))?;
                let mut groups = HashMap::new();
                for (index, row) in rows.iter().enumerate() {
                    if let Some(field) = row[column] {
                        groups
                            .entry((&row[..column], &row[column + 1..], &field.ty))
                            .or_insert_with(Vec::new)
                            .push(index);
                    }
                }
                let mut remove = Vec::new();
                for ((_, _, ty), indices) in groups {
                    if self.component(ty, indices.iter().filter_map(|&i| rows[i][column]))? {
                        remove.extend(indices);
                    }
                }
                for i in remove {
                    rows[i][column] = None;
                    changed = true;
                    if rows[i].iter().all(Option::is_none) {
                        return Ok(true);
                    }
                }
            }
            if !changed {
                return Ok(false);
            }
        }
    }

    fn component<'a>(
        &mut self,
        ty: &Ty,
        fields: impl Iterator<Item = &'a Component>,
    ) -> Result<bool> {
        let mut coverage = Coverage::default();
        let mut nested = HashMap::new();
        for field in fields {
            match &field.restriction {
                Restriction::Any => return Ok(true),
                Restriction::Type(pattern) => coverage.add(pattern),
                Restriction::Record(record, components) => {
                    nested
                        .entry(record)
                        .or_insert_with(Vec::new)
                        .push(components.as_slice());
                }
            }
        }
        for (record, rows) in nested {
            if self.record(rows.into_iter())? {
                coverage
                    .records
                    .insert(record.class_name().at(self.at)?.to_owned());
            }
        }
        coverage.covers_permitted(self.symbols, ty, self.at)
    }
}
