use crate::{BufferRevision, EditDelta, EditOrigin, SelectionSet, TextChange};

/// Applied undo/redo step returned by `UndoTree` to `Buffer`.
#[derive(Debug, Clone)]
pub struct UndoStep {
    pub origin: EditOrigin,
    pub changes: Vec<TextChange>,
    pub selections: Option<SelectionSet>,
}

#[derive(Debug, Clone)]
struct UndoNode {
    parent: Option<usize>,
    children: Vec<usize>,
    last_active_child: Option<usize>,
    origin: EditOrigin,
    forward_changes: Vec<TextChange>,
    inverse_changes: Vec<TextChange>,
    selections_before: Option<SelectionSet>,
    selections_after: Option<SelectionSet>,
    _forward_delta: EditDelta,
    _created_rev: BufferRevision,
}

/// Client-attributed branching undo/redo tree.
/// Undo and redo move the active cursor in the tree without creating new edit nodes.
#[derive(Debug, Clone)]
pub struct UndoTree {
    nodes: Vec<UndoNode>,
    current: usize,
}

impl Default for UndoTree {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoTree {
    #[must_use]
    pub fn new() -> Self {
        let root = UndoNode {
            parent: None,
            children: Vec::new(),
            last_active_child: None,
            origin: EditOrigin::System,
            forward_changes: Vec::new(),
            inverse_changes: Vec::new(),
            selections_before: None,
            selections_after: None,
            _forward_delta: EditDelta::empty(BufferRevision(0), BufferRevision(0)),
            _created_rev: BufferRevision(0),
        };
        Self {
            nodes: vec![root],
            current: 0,
        }
    }

    #[must_use]
    pub const fn current_node_id(&self) -> usize {
        self.current
    }

    #[must_use]
    pub const fn can_undo(&self) -> bool {
        self.current != 0
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.nodes
            .get(self.current)
            .is_some_and(|n| !n.children.is_empty())
    }

    #[must_use]
    pub fn current_children_count(&self) -> usize {
        self.nodes
            .get(self.current)
            .map_or(0, |n| n.children.len())
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        origin: EditOrigin,
        forward_changes: Vec<TextChange>,
        inverse_changes: Vec<TextChange>,
        forward_delta: EditDelta,
        created_rev: BufferRevision,
        selections_before: Option<SelectionSet>,
        selections_after: Option<SelectionSet>,
    ) -> usize {
        let new_id = self.nodes.len();
        let parent_id = self.current;
        self.nodes.push(UndoNode {
            parent: Some(parent_id),
            children: Vec::new(),
            last_active_child: None,
            origin,
            forward_changes,
            inverse_changes,
            selections_before,
            selections_after,
            _forward_delta: forward_delta,
            _created_rev: created_rev,
        });
        if let Some(parent) = self.nodes.get_mut(parent_id) {
            parent.children.push(new_id);
            parent.last_active_child = Some(new_id);
        }
        self.current = new_id;
        new_id
    }

    /// Move one step toward the root and return the inverse changes to apply.
    pub fn undo(&mut self) -> Option<UndoStep> {
        let node = self.nodes.get(self.current)?.clone();
        let parent_id = node.parent?;
        self.current = parent_id;
        Some(UndoStep {
            origin: node.origin,
            changes: node.inverse_changes,
            selections: node.selections_before,
        })
    }

    /// Move one step down the most recently active child branch.
    pub fn redo(&mut self) -> Option<UndoStep> {
        let target_child = {
            let cur = self.nodes.get(self.current)?;
            cur.last_active_child.or_else(|| cur.children.last().copied())?
        };
        self.step_into_child(target_child)
    }

    /// Move one step down a specific child branch index (`0..current_children_count()`).
    pub fn redo_branch(&mut self, branch_index: usize) -> Option<UndoStep> {
        let target_child = self
            .nodes
            .get(self.current)?
            .children
            .get(branch_index)
            .copied()?;
        self.step_into_child(target_child)
    }

    fn step_into_child(&mut self, target_child: usize) -> Option<UndoStep> {
        let child = self.nodes.get(target_child)?.clone();
        if let Some(cur) = self.nodes.get_mut(self.current) {
            cur.last_active_child = Some(target_child);
        }
        self.current = target_child;
        Some(UndoStep {
            origin: child.origin,
            changes: child.forward_changes,
            selections: child.selections_after,
        })
    }
}
