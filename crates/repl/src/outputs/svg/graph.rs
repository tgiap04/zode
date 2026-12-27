//! The elements of an SVG as a graph. None of this calls itself, so that no
//! input uses up the stack here instead of in the renderer.

use anyhow::{Result, bail};
use i18n::mark;

/// How one element, by its index, leads the renderer to another.
#[derive(Clone, Copy)]
pub(super) enum Edge {
    /// The target is made again each time that the element is.
    Makes(usize),
    /// The target is only looked at.
    Reads(usize),
}

impl Edge {
    pub(super) fn target(self) -> usize {
        match self {
            Edge::Makes(target) | Edge::Reads(target) => target,
        }
    }
}

/// The elements that the first one leads to, each after all that it leads to.
/// The renderer calls itself or goes on for every reference, so one that goes in
/// a circle never ends.
pub(super) fn referenced_first(edges: &[Vec<Edge>]) -> Result<Vec<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Unseen,
        Open,
        Done,
    }

    let mut states = vec![State::Unseen; edges.len()];
    let mut order = Vec::with_capacity(edges.len());
    let mut open = vec![(0usize, 0usize)];
    if let Some(first) = states.first_mut() {
        *first = State::Open;
    }
    while let Some((element, next)) = open.last_mut() {
        let element = *element;
        let edge = edges.get(element).and_then(|edges| edges.get(*next));
        *next = next.saturating_add(1);
        match edge {
            Some(edge) => match states.get_mut(edge.target()) {
                Some(state @ State::Unseen) => {
                    *state = State::Open;
                    open.push((edge.target(), 0));
                }
                Some(State::Open) => bail!(mark("its references go in a circle")),
                _ => {}
            },
            None => {
                if let Some(state) = states.get_mut(element) {
                    *state = State::Done;
                }
                order.push(element);
                open.pop();
            }
        }
    }
    Ok(order)
}

/// How many levels there are from each element down, itself included.
pub(super) fn heights(edges: &[Vec<Edge>], order: &[usize]) -> Vec<usize> {
    let mut heights = vec![1usize; edges.len()];
    for &element in order {
        let tallest = edges
            .get(element)
            .into_iter()
            .flatten()
            .filter_map(|edge| heights.get(edge.target()))
            .max();
        if let Some(&tallest) = tallest
            && let Some(height) = heights.get_mut(element)
        {
            *height = tallest.saturating_add(1);
        }
    }
    heights
}

/// How many times each element is made when the first one is made once.
pub(super) fn times(edges: &[Vec<Edge>], order: &[usize]) -> Vec<u64> {
    let mut times = vec![0u64; edges.len()];
    if let Some(first) = times.first_mut() {
        *first = 1;
    }
    for &element in order.iter().rev() {
        let made = times.get(element).copied().unwrap_or(0);
        for edge in edges.get(element).into_iter().flatten() {
            if let Edge::Makes(target) = *edge
                && let Some(target) = times.get_mut(target)
            {
                *target = target.saturating_add(made);
            }
        }
    }
    times
}
