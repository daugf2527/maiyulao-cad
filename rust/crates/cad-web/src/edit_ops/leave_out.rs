//! Concurrent group-probing algorithm (`web/server/editing/leaveOut.ts`) that leaves
//! protected objects out of a selection and retains linked partners across groups.

use super::request::EditTarget;
use crate::backend::WebError;
use std::collections::HashSet;

const GROUPS: usize = 6;

/// Refusal returned by a single probe attempt.
#[derive(Debug, Clone, Default)]
pub struct Refusal {
    pub handles: HashSet<String>,
    pub linked: bool,
}

fn without(targets: &[EditTarget], refusal: &Refusal) -> Vec<EditTarget> {
    targets
        .iter()
        .filter(|t| !refusal.handles.contains(&t.handle_hex))
        .cloned()
        .collect()
}

/// Find the subset of `targets` that can be edited together by probing groups concurrently.
pub fn leave_out<F>(targets: Vec<EditTarget>, attempt: F) -> Result<Vec<EditTarget>, WebError>
where
    F: Fn(&[EditTarget], bool) -> Result<Refusal, WebError> + Sync,
{
    let first = attempt(&targets, true)?;
    if first.handles.is_empty() {
        return Ok(targets);
    }

    let rest = without(&targets, &first);
    let mut allowed: Vec<EditTarget> = Vec::new();
    if !rest.is_empty() {
        let size = rest.len().div_ceil(GROUPS).max(1);
        let chunks: Vec<&[EditTarget]> = rest.chunks(size).collect();
        let group_results: Vec<Result<Vec<EditTarget>, WebError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|chunk| scope.spawn(|| probe_group(chunk, &attempt)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(WebError::internal("Edit probe thread failed.")))
                })
                .collect()
        });
        for res in group_results {
            allowed.extend(res?);
        }
    }

    let mut left = allowed;
    while !left.is_empty() {
        let refusal = attempt(&left, true)?;
        if refusal.handles.is_empty() {
            break;
        }
        left = without(&left, &refusal);
    }
    Ok(left)
}

fn probe_group<F>(group: &[EditTarget], attempt: &F) -> Result<Vec<EditTarget>, WebError>
where
    F: Fn(&[EditTarget], bool) -> Result<Refusal, WebError> + Sync,
{
    let mut undecided = Vec::new();
    let mut left = group.to_vec();
    while !left.is_empty() {
        let refusal = attempt(&left, false)?;
        if refusal.handles.is_empty() {
            break;
        }
        if refusal.linked {
            for target in &left {
                if refusal.handles.contains(&target.handle_hex) {
                    undecided.push(target.clone());
                }
            }
        }
        left = without(&left, &refusal);
    }
    left.extend(undecided);
    Ok(left)
}
