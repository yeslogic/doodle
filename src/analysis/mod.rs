pub(crate) mod fixed;

pub(crate) mod match_tree;
#[cfg(test)]
pub(crate) use match_tree::MATCH_TREE_MAX_DEPTH;
pub use match_tree::{MatchTree, MaybeTyped};
pub(crate) use match_tree::{Next, NextDependence};

pub(crate) mod recursion;
