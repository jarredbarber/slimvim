use crate::{
    Buffer, BufferId, BufferRevision, CoreError, FoldRange, MappingBias, SelectionSet, TabId,
    Transaction, TransactionReceipt, ViewId, ViewState, Viewport,
};
use serde::{Deserialize, Serialize};
use slimvim_protocol::{BaseRevision, Uri};
use slimvim_syntax::SyntaxLanguage;
use std::collections::{BTreeMap, HashMap};

/// Split direction in the workspace layout tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitDirection {
    Horizontal,
    Vertical,
}

/// Binary split tree node referencing open `ViewId` leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitNode {
    Leaf {
        view_id: ViewId,
    },
    Split {
        direction: SplitDirection,
        ratio_milli: u16,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    pub fn collect_leaves(&self, out: &mut Vec<ViewId>) {
        match self {
            Self::Leaf { view_id } => out.push(*view_id),
            Self::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    fn contains_leaf(&self, target: ViewId) -> bool {
        match self {
            Self::Leaf { view_id } => *view_id == target,
            Self::Split { first, second, .. } => {
                first.contains_leaf(target) || second.contains_leaf(target)
            }
        }
    }

    fn split_leaf(
        &mut self,
        target: ViewId,
        new_view: ViewId,
        direction: SplitDirection,
    ) -> bool {
        match self {
            Self::Leaf { view_id } if *view_id == target => {
                let existing = Self::Leaf { view_id: *view_id };
                let created = Self::Leaf { view_id: new_view };
                *self = Self::Split {
                    direction,
                    ratio_milli: 500,
                    first: Box::new(existing),
                    second: Box::new(created),
                };
                true
            }
            Self::Leaf { .. } => false,
            Self::Split { first, second, .. } => {
                first.split_leaf(target, new_view, direction)
                    || second.split_leaf(target, new_view, direction)
            }
        }
    }

    fn remove_leaf(&mut self, target: ViewId) -> RemoveLeafResult {
        match self {
            Self::Leaf { view_id } => {
                if *view_id == target {
                    RemoveLeafResult::RemovedThisLeaf
                } else {
                    RemoveLeafResult::NotFound
                }
            }
            Self::Split { first, second, .. } => {
                match first.remove_leaf(target) {
                    RemoveLeafResult::RemovedThisLeaf => {
                        *self = second.as_ref().clone();
                        return RemoveLeafResult::Collapsed;
                    }
                    RemoveLeafResult::Collapsed => return RemoveLeafResult::Collapsed,
                    RemoveLeafResult::NotFound => {}
                }
                match second.remove_leaf(target) {
                    RemoveLeafResult::RemovedThisLeaf => {
                        *self = first.as_ref().clone();
                        RemoveLeafResult::Collapsed
                    }
                    RemoveLeafResult::Collapsed => RemoveLeafResult::Collapsed,
                    RemoveLeafResult::NotFound => RemoveLeafResult::NotFound,
                }
            }
        }
    }
}

enum RemoveLeafResult {
    NotFound,
    RemovedThisLeaf,
    Collapsed,
}

/// Serializable snapshot of buffer registry metadata for session persistence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferSessionState {
    pub id: BufferId,
    pub uri: Uri,
    pub base_revision: Option<BaseRevision>,
    pub dirty: bool,
    pub language_id: Option<String>,
}

/// Serializable snapshot of a `ViewState` for session persistence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewSessionState {
    pub id: ViewId,
    pub buffer_id: BufferId,
    pub selections: SelectionSet,
    pub viewport: Viewport,
    pub folds: Vec<FoldRange>,
}

/// One tab page owning an independent split tree and active view focus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabPage {
    pub id: TabId,
    pub root_split: Option<SplitNode>,
    pub active_view: Option<ViewId>,
}

/// Complete serializable workspace layout and session restore metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSession {
    pub buffers: Vec<BufferSessionState>,
    pub views: Vec<ViewSessionState>,
    pub root_split: Option<SplitNode>,
    pub active_view: Option<ViewId>,
    #[serde(default)]
    pub tabs: Vec<TabPage>,
    #[serde(default)]
    pub active_tab: usize,
}

/// Owns all open `Buffer`s, `ViewState` splits, tab pages, active focus, and URI registry.
pub struct Workspace {
    buffers: BTreeMap<BufferId, Buffer>,
    uri_index: HashMap<Uri, BufferId>,
    views: BTreeMap<ViewId, ViewState>,
    tabs: Vec<TabPage>,
    active_tab: usize,
    next_buffer_id: u64,
    next_view_id: u64,
    next_tab_id: u64,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffers: BTreeMap::new(),
            uri_index: HashMap::new(),
            views: BTreeMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            next_buffer_id: 1,
            next_view_id: 1,
            next_tab_id: 1,
        }
    }

    #[must_use]
    pub fn tabs(&self) -> &[TabPage] {
        &self.tabs
    }

    #[must_use]
    pub const fn active_tab_index(&self) -> usize {
        self.active_tab
    }

    #[must_use]
    pub fn active_tab(&self) -> Option<&TabPage> {
        self.tabs.get(self.active_tab)
    }

    #[must_use]
    pub fn active_tab_id(&self) -> Option<TabId> {
        self.active_tab().map(|tab| tab.id)
    }

    #[must_use]
    pub fn view_count(&self) -> usize {
        self.views.len()
    }

    #[must_use]
    pub fn active_view_id(&self) -> Option<ViewId> {
        self.active_tab().and_then(|tab| tab.active_view)
    }

    #[must_use]
    pub fn root_split(&self) -> Option<&SplitNode> {
        self.active_tab().and_then(|tab| tab.root_split.as_ref())
    }

    #[must_use]
    pub fn buffer(&self, id: BufferId) -> Option<&Buffer> {
        self.buffers.get(&id)
    }

    #[must_use]
    pub fn buffer_mut(&mut self, id: BufferId) -> Option<&mut Buffer> {
        self.buffers.get_mut(&id)
    }

    #[must_use]
    pub fn buffer_ids(&self) -> Vec<BufferId> {
        self.buffers.keys().copied().collect()
    }

    #[must_use]
    pub fn buffer_id_for_uri(&self, uri: &Uri) -> Option<BufferId> {
        self.uri_index.get(uri).copied()
    }

    #[must_use]
    pub fn view(&self, id: ViewId) -> Option<&ViewState> {
        self.views.get(&id)
    }

    #[must_use]
    pub fn view_mut(&mut self, id: ViewId) -> Option<&mut ViewState> {
        self.views.get_mut(&id)
    }

    #[must_use]
    pub fn view_ids(&self) -> Vec<ViewId> {
        self.views.keys().copied().collect()
    }

    #[must_use]
    pub fn active_view(&self) -> Option<&ViewState> {
        self.active_view_id().and_then(|id| self.views.get(&id))
    }

    /// Replace an existing buffer's contents and revision in place (or open it if absent)
    /// and make it active in the current view. Used for WAL replay and clean disk reloads.
    pub fn replace_or_open_buffer(
        &mut self,
        uri: Uri,
        text: &str,
        base_revision: Option<BaseRevision>,
        buffer_revision: BufferRevision,
        language_id: Option<&str>,
    ) -> Result<(BufferId, ViewId), CoreError> {
        let language = language_id.and_then(SyntaxLanguage::from_id);
        let buffer_id = if let Some(&existing_id) = self.uri_index.get(&uri) {
            let buf = Buffer::new(existing_id, uri, text)
                .with_base_revision(base_revision)
                .with_revision(buffer_revision)
                .with_language(language)?;
            self.buffers.insert(existing_id, buf);
            existing_id
        } else {
            let id = BufferId(self.next_buffer_id);
            self.next_buffer_id = self.next_buffer_id.saturating_add(1);
            let buf = Buffer::new(id, uri.clone(), text)
                .with_base_revision(base_revision)
                .with_revision(buffer_revision)
                .with_language(language)?;
            self.buffers.insert(id, buf);
            self.uri_index.insert(uri, id);
            id
        };

        if let Some(active_id) = self.active_view_id()
            && let Some(active) = self.views.get_mut(&active_id)
            && let Some(buf) = self.buffers.get(&buffer_id)
        {
            assign_view_buffer(active, buf);
            return Ok((buffer_id, active_id));
        }

        let view_id = self.alloc_view(buffer_id);
        self.set_current_tab_single_view(view_id);
        Ok((buffer_id, view_id))
    }

    pub fn redo_branch(
        &mut self,
        view_id: ViewId,
        branch_index: usize,
    ) -> Result<Option<TransactionReceipt>, CoreError> {
        let view = self
            .views
            .get(&view_id)
            .ok_or(CoreError::ViewNotFound(view_id))?;
        let buffer_id = view.buffer_id;
        let buf = self
            .buffers
            .get_mut(&buffer_id)
            .ok_or(CoreError::BufferNotFound(buffer_id))?;
        let Some(receipt) = buf.redo_branch(branch_index)? else {
            return Ok(None);
        };

        self.sync_views_after_undo_redo(buffer_id, view_id, &receipt);
        Ok(Some(receipt))
    }
    pub fn ensure_buffer_with_language_id(
        &mut self,
        uri: Uri,
        text: &str,
        base_revision: Option<BaseRevision>,
        language_id: Option<&str>,
    ) -> Result<BufferId, CoreError> {
        let language = language_id.and_then(SyntaxLanguage::from_id);
        self.ensure_buffer(uri, text, base_revision, language)
    }

    /// Ensure a `Buffer` for `uri` exists in the workspace without assigning or altering views.
    pub fn ensure_buffer(
        &mut self,
        uri: Uri,
        text: &str,
        base_revision: Option<BaseRevision>,
        language: Option<SyntaxLanguage>,
    ) -> Result<BufferId, CoreError> {
        if let Some(&existing_id) = self.uri_index.get(&uri) {
            return Ok(existing_id);
        }
        let id = BufferId(self.next_buffer_id);
        self.next_buffer_id = self.next_buffer_id.saturating_add(1);
        let buf = Buffer::new(id, uri.clone(), text)
            .with_base_revision(base_revision)
            .with_language(language)?;
        self.buffers.insert(id, buf);
        self.uri_index.insert(uri, id);
        Ok(id)
    }

    /// Re-anchor `buffer_id` to `new_uri`, updating `uri_index` and optionally syntax language.
    pub fn rename_buffer_uri(
        &mut self,
        buffer_id: BufferId,
        new_uri: Uri,
        language_id: Option<&str>,
    ) -> Result<(), CoreError> {
        let old_uri = self
            .buffers
            .get(&buffer_id)
            .ok_or(CoreError::BufferNotFound(buffer_id))?
            .uri()
            .clone();

        if let Some(&existing_id) = self.uri_index.get(&new_uri)
            && existing_id != buffer_id
        {
            return Err(CoreError::UriAlreadyOpen(new_uri));
        }

        let buf = self
            .buffers
            .get_mut(&buffer_id)
            .ok_or(CoreError::BufferNotFound(buffer_id))?;

        if let Some(id) = language_id {
            buf.set_language(SyntaxLanguage::from_id(id))?;
        }
        if old_uri != new_uri {
            self.uri_index.remove(&old_uri);
            buf.set_uri(new_uri.clone());
            self.uri_index.insert(new_uri, buffer_id);
        }
        Ok(())
    }

    pub fn open_buffer_with_language_id(
        &mut self,
        uri: Uri,
        text: &str,
        base_revision: Option<BaseRevision>,
        language_id: Option<&str>,
    ) -> Result<(BufferId, ViewId), CoreError> {
        let language = language_id.and_then(SyntaxLanguage::from_id);
        self.open_buffer(uri, text, base_revision, language)
    }

    /// Open a buffer by `Uri` (reusing any already-open buffer for that `Uri`)
    /// and ensure an active view exists pointing to it.
    pub fn open_buffer(
        &mut self,
        uri: Uri,
        text: &str,
        base_revision: Option<BaseRevision>,
        language: Option<SyntaxLanguage>,
    ) -> Result<(BufferId, ViewId), CoreError> {
        let buffer_id = self.ensure_buffer(uri, text, base_revision, language)?;

        if let Some(active_id) = self.active_view_id()
            && let Some(active) = self.views.get_mut(&active_id)
        {
            if active.buffer_id == buffer_id {
                return Ok((buffer_id, active_id));
            }
            if let Some(buf) = self.buffers.get(&buffer_id) {
                assign_view_buffer(active, buf);
                return Ok((buffer_id, active_id));
            }
        }

        let view_id = self.alloc_view(buffer_id);
        self.set_current_tab_single_view(view_id);
        Ok((buffer_id, view_id))
    }

    /// Split `target_view` into two panes. When `buffer_id` is `None`, the new split
    /// presents the same `BufferId` with its own independent `ViewState`.
    pub fn split_view(
        &mut self,
        target_view: ViewId,
        direction: SplitDirection,
        buffer_id: Option<BufferId>,
    ) -> Result<ViewId, CoreError> {
        let existing_buffer_id = self
            .views
            .get(&target_view)
            .ok_or(CoreError::ViewNotFound(target_view))?
            .buffer_id;
        let resolved_buffer = buffer_id.unwrap_or(existing_buffer_id);
        if !self.buffers.contains_key(&resolved_buffer) {
            return Err(CoreError::BufferNotFound(resolved_buffer));
        }

        let new_view_id = self.alloc_view(resolved_buffer);
        let tab_idx = self.tab_index_for_view(target_view);
        if let Some(idx) = tab_idx
            && let Some(tab) = self.tabs.get_mut(idx)
        {
            if let Some(root) = tab.root_split.as_mut() {
                root.split_leaf(target_view, new_view_id, direction);
            } else {
                tab.root_split = Some(SplitNode::Leaf {
                    view_id: new_view_id,
                });
            }
            tab.active_view = Some(new_view_id);
            self.active_tab = idx;
        } else {
            self.set_current_tab_single_view(new_view_id);
        }
        Ok(new_view_id)
    }

    pub fn focus_view(&mut self, view_id: ViewId) -> Result<(), CoreError> {
        if !self.views.contains_key(&view_id) {
            return Err(CoreError::ViewNotFound(view_id));
        }
        if let Some(idx) = self.tab_index_for_view(view_id) {
            self.active_tab = idx;
            if let Some(tab) = self.tabs.get_mut(idx) {
                tab.active_view = Some(view_id);
            }
        } else if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.active_view = Some(view_id);
        }
        Ok(())
    }

    /// Cycle the buffer displayed in `view_id` by `delta` (`+1` next, `-1` previous).
    pub fn cycle_buffer(&mut self, view_id: ViewId, delta: isize) -> Result<BufferId, CoreError> {
        let current_buf_id = self
            .views
            .get(&view_id)
            .ok_or(CoreError::ViewNotFound(view_id))?
            .buffer_id;

        if delta == 0 {
            return Ok(current_buf_id);
        }

        let ids = self.buffer_ids();
        let len = ids.len();
        if len == 0 {
            return Err(CoreError::BufferNotFound(current_buf_id));
        }

        let pos = ids
            .iter()
            .position(|&id| id == current_buf_id)
            .unwrap_or(0);
        let step = delta.unsigned_abs() % len;
        let next_idx = if delta >= 0 {
            (pos + step) % len
        } else {
            (pos + len - step) % len
        };
        let next_id = ids
            .get(next_idx)
            .copied()
            .ok_or(CoreError::BufferNotFound(current_buf_id))?;

        if next_id != current_buf_id
            && let Some(buf) = self.buffers.get(&next_id)
            && let Some(view) = self.views.get_mut(&view_id)
        {
            assign_view_buffer(view, buf);
        }
        Ok(next_id)
    }

    pub fn close_view(&mut self, view_id: ViewId) -> Result<(), CoreError> {
        if !self.views.contains_key(&view_id) {
            return Err(CoreError::ViewNotFound(view_id));
        }
        if self.views.len() <= 1 {
            return Err(CoreError::CannotCloseLastView);
        }
        let tab_idx = self.tab_index_for_view(view_id);
        self.views.remove(&view_id);

        if let Some(idx) = tab_idx {
            let mut remove_tab = false;
            if let Some(tab) = self.tabs.get_mut(idx) {
                if let Some(root) = tab.root_split.as_mut() {
                    if matches!(root.remove_leaf(view_id), RemoveLeafResult::RemovedThisLeaf) {
                        tab.root_split = None;
                        tab.active_view = None;
                        remove_tab = true;
                    } else if tab.active_view == Some(view_id) {
                        let mut leaves = Vec::new();
                        root.collect_leaves(&mut leaves);
                        tab.active_view = leaves.first().copied();
                        if tab.active_view.is_none() {
                            remove_tab = true;
                        }
                    }
                } else {
                    remove_tab = true;
                }
            }
            if remove_tab {
                self.tabs.remove(idx);
                if idx < self.active_tab {
                    self.active_tab = self.active_tab.saturating_sub(1);
                } else if self.active_tab >= self.tabs.len() {
                    self.active_tab = self.tabs.len().saturating_sub(1);
                }
            }
        }
        Ok(())
    }

    /// Create a new tab page inserted after the active tab and focus it.
    /// When `buffer_id` is `None`, opens the active buffer (or a new scratch buffer if empty).
    pub fn tab_new(&mut self, buffer_id: Option<BufferId>) -> Result<(TabId, ViewId), CoreError> {
        let resolved_buffer = match buffer_id {
            Some(id) => {
                if !self.buffers.contains_key(&id) {
                    return Err(CoreError::BufferNotFound(id));
                }
                id
            }
            None => match self
                .active_view()
                .map(|v| v.buffer_id)
                .or_else(|| self.buffers.keys().next().copied())
            {
                Some(id) => id,
                None => {
                    let id = BufferId(self.next_buffer_id);
                    self.next_buffer_id = self.next_buffer_id.saturating_add(1);
                    let uri = Uri::mem(&format!("untitled-{}", self.next_tab_id))
                        .map_err(|_| CoreError::BufferNotFound(id))?;
                    let buf = Buffer::new(id, uri.clone(), "");
                    self.buffers.insert(id, buf);
                    self.uri_index.insert(uri, id);
                    id
                }
            },
        };

        let view_id = self.alloc_view(resolved_buffer);
        let tab_id = self.alloc_tab_id();
        let tab = TabPage {
            id: tab_id,
            root_split: Some(SplitNode::Leaf { view_id }),
            active_view: Some(view_id),
        };
        let insert_idx = if self.tabs.is_empty() {
            0
        } else {
            self.active_tab.saturating_add(1).min(self.tabs.len())
        };
        self.tabs.insert(insert_idx, tab);
        self.active_tab = insert_idx;
        Ok((tab_id, view_id))
    }

    /// Close `tab_id` (or the active tab when `None`), removing all of its views.
    pub fn tab_close(&mut self, tab_id: Option<TabId>) -> Result<(), CoreError> {
        if self.tabs.len() <= 1 {
            return Err(CoreError::CannotCloseLastTab);
        }
        let idx = match tab_id {
            Some(id) => self
                .tabs
                .iter()
                .position(|t| t.id == id)
                .ok_or(CoreError::TabNotFound(id))?,
            None => {
                if self.active_tab < self.tabs.len() {
                    self.active_tab
                } else {
                    return Err(CoreError::CannotCloseLastTab);
                }
            }
        };
        let removed = self.tabs.remove(idx);
        self.remove_tab_views(&removed);
        if idx < self.active_tab {
            self.active_tab = self.active_tab.saturating_sub(1);
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        Ok(())
    }

    /// Move to the next tab page `count` steps forward, wrapping around.
    pub fn tab_next(&mut self, count: usize) -> Result<TabId, CoreError> {
        let len = self.tabs.len();
        if len == 0 {
            return Err(CoreError::TabIndexOutOfBounds { index: 0, len: 0 });
        }
        self.active_tab = (self.active_tab + (count % len)) % len;
        self.tabs
            .get(self.active_tab)
            .map(|t| t.id)
            .ok_or(CoreError::TabIndexOutOfBounds {
                index: self.active_tab,
                len,
            })
    }

    /// Move to the previous tab page `count` steps backward, wrapping around.
    pub fn tab_prev(&mut self, count: usize) -> Result<TabId, CoreError> {
        let len = self.tabs.len();
        if len == 0 {
            return Err(CoreError::TabIndexOutOfBounds { index: 0, len: 0 });
        }
        let step = count % len;
        self.active_tab = (self.active_tab + len - step) % len;
        self.tabs
            .get(self.active_tab)
            .map(|t| t.id)
            .ok_or(CoreError::TabIndexOutOfBounds {
                index: self.active_tab,
                len,
            })
    }

    /// Focus the tab at 0-based `index`.
    pub fn tab_focus(&mut self, index: usize) -> Result<TabId, CoreError> {
        let len = self.tabs.len();
        let tab = self
            .tabs
            .get(index)
            .ok_or(CoreError::TabIndexOutOfBounds { index, len })?;
        let id = tab.id;
        self.active_tab = index;
        Ok(id)
    }

    /// Close every tab except the currently active tab.
    pub fn tab_only(&mut self) -> Result<(), CoreError> {
        if self.tabs.len() <= 1 {
            return Ok(());
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = 0;
        }
        let kept = self.tabs.remove(self.active_tab);
        let removed_tabs = std::mem::take(&mut self.tabs);
        for tab in &removed_tabs {
            self.remove_tab_views(tab);
        }
        self.tabs.push(kept);
        self.active_tab = 0;
        Ok(())
    }

    /// Commit an atomic `Transaction` across the target `Buffer`, target `ViewState`,
    /// and forward-map selections in all sibling splits sharing that `BufferId`.
    pub fn apply_transaction(
        &mut self,
        tx: Transaction,
    ) -> Result<TransactionReceipt, CoreError> {
        let selections_before = if let Some(target_view_id) = tx.target_view {
            let view = self
                .views
                .get(&target_view_id)
                .ok_or(CoreError::ViewNotFound(target_view_id))?;
            if view.buffer_id != tx.target_buffer {
                return Err(CoreError::ViewBufferMismatch {
                    view_id: target_view_id,
                    view_buffer: view.buffer_id,
                    target_buffer: tx.target_buffer,
                });
            }
            Some(view.selections().clone())
        } else {
            None
        };

        let buf = self
            .buffers
            .get_mut(&tx.target_buffer)
            .ok_or(CoreError::BufferNotFound(tx.target_buffer))?;

        let receipt = buf.apply_transaction_with_selections(&tx, selections_before)?;

        if let Some(target_view_id) = tx.target_view
            && let Some(view) = self.views.get_mut(&target_view_id)
        {
            if let Some(sel) = &tx.selection_update {
                view.set_selections(sel.clone(), buf);
            } else if receipt.text_changed {
                view.map_selections_forward(&receipt.delta, MappingBias::Right, buf);
            }
            if let Some(vp) = tx.viewport_update {
                view.viewport = vp;
            }
        }

        if receipt.text_changed {
            for (vid, view) in &mut self.views {
                if view.buffer_id == tx.target_buffer && Some(*vid) != tx.target_view {
                    view.map_selections_forward(&receipt.delta, MappingBias::Right, buf);
                }
            }
        }

        Ok(receipt)
    }

    pub fn undo(&mut self, view_id: ViewId) -> Result<Option<TransactionReceipt>, CoreError> {
        let view = self
            .views
            .get(&view_id)
            .ok_or(CoreError::ViewNotFound(view_id))?;
        let buffer_id = view.buffer_id;

        let buf = self
            .buffers
            .get_mut(&buffer_id)
            .ok_or(CoreError::BufferNotFound(buffer_id))?;
        let Some(receipt) = buf.undo()? else {
            return Ok(None);
        };

        self.sync_views_after_undo_redo(buffer_id, view_id, &receipt);
        Ok(Some(receipt))
    }

    pub fn redo(&mut self, view_id: ViewId) -> Result<Option<TransactionReceipt>, CoreError> {
        let view = self
            .views
            .get(&view_id)
            .ok_or(CoreError::ViewNotFound(view_id))?;
        let buffer_id = view.buffer_id;

        let buf = self
            .buffers
            .get_mut(&buffer_id)
            .ok_or(CoreError::BufferNotFound(buffer_id))?;
        let Some(receipt) = buf.redo()? else {
            return Ok(None);
        };

        self.sync_views_after_undo_redo(buffer_id, view_id, &receipt);
        Ok(Some(receipt))
    }

    fn sync_views_after_undo_redo(
        &mut self,
        buffer_id: BufferId,
        origin_view: ViewId,
        receipt: &TransactionReceipt,
    ) {
        let Some(buf) = self.buffers.get(&buffer_id) else {
            return;
        };
        for (vid, view) in &mut self.views {
            if view.buffer_id != buffer_id {
                continue;
            }
            if *vid == origin_view {
                if let Some(sel) = &receipt.selections_after {
                    view.set_selections(sel.clone(), buf);
                } else {
                    view.map_selections_forward(&receipt.delta, MappingBias::Right, buf);
                }
            } else {
                view.map_selections_forward(&receipt.delta, MappingBias::Right, buf);
            }
        }
    }

    #[must_use]
    pub fn session_snapshot(&self) -> WorkspaceSession {
        let buffers = self
            .buffers
            .values()
            .map(|b| BufferSessionState {
                id: b.id(),
                uri: b.uri().clone(),
                base_revision: b.base_revision().cloned(),
                dirty: b.is_dirty(),
                language_id: b.syntax().map(|s| s.language().id().to_owned()),
            })
            .collect();

        let views = self
            .views
            .values()
            .map(|v| ViewSessionState {
                id: v.id,
                buffer_id: v.buffer_id,
                selections: v.selections().clone(),
                viewport: v.viewport,
                folds: v.folds().to_vec(),
            })
            .collect();

        WorkspaceSession {
            buffers,
            views,
            root_split: self.root_split().cloned(),
            active_view: self.active_view_id(),
            tabs: self.tabs.clone(),
            active_tab: self.active_tab,
        }
    }

    /// Reconstruct a `Workspace` from a persisted `WorkspaceSession` using a
    /// caller-provided content loader for each buffer `Uri`.
    pub fn restore_session<F>(
        session: &WorkspaceSession,
        mut load_text: F,
    ) -> Result<Self, CoreError>
    where
        F: FnMut(&BufferSessionState) -> String,
    {
        let mut ws = Self::new();
        let mut max_buf_id = 0u64;
        for b in &session.buffers {
            max_buf_id = max_buf_id.max(b.id.0);
            let text = load_text(b);
            let lang = b
                .language_id
                .as_deref()
                .and_then(SyntaxLanguage::from_id);
            let mut buf = Buffer::new(b.id, b.uri.clone(), &text)
                .with_base_revision(b.base_revision.clone())
                .with_language(lang)?;
            if b.dirty {
                let mark = Transaction::builder(b.id)
                    .record_undo(false)
                    .mark_dirty(true)
                    .build();
                buf.apply_transaction(&mark)?;
            }
            ws.uri_index.insert(b.uri.clone(), b.id);
            ws.buffers.insert(b.id, buf);
        }
        ws.next_buffer_id = max_buf_id.saturating_add(1);

        let mut max_view_id = 0u64;
        for v in &session.views {
            max_view_id = max_view_id.max(v.id.0);
            if let Some(buf) = ws.buffers.get(&v.buffer_id) {
                let mut view = ViewState::new(v.id, v.buffer_id);
                view.viewport = v.viewport;
                view.set_selections(v.selections.clone(), buf);
                for fold in &v.folds {
                    view.add_fold(fold.clone());
                }
                ws.views.insert(v.id, view);
            }
        }
        ws.next_view_id = max_view_id.saturating_add(1);

        if session.tabs.is_empty() {
            let legacy_active = session
                .active_view
                .filter(|id| ws.views.contains_key(id))
                .or_else(|| ws.views.keys().next().copied());
            if session.root_split.is_some() || legacy_active.is_some() {
                let id = ws.alloc_tab_id();
                ws.tabs.push(TabPage {
                    id,
                    root_split: session.root_split.clone(),
                    active_view: legacy_active,
                });
                ws.active_tab = 0;
            }
        } else {
            let mut max_tab_id = 0u64;
            for tab in &session.tabs {
                max_tab_id = max_tab_id.max(tab.id.0);
                let active_view = tab
                    .active_view
                    .filter(|id| ws.views.contains_key(id))
                    .or_else(|| {
                        let mut leaves = Vec::new();
                        if let Some(root) = &tab.root_split {
                            root.collect_leaves(&mut leaves);
                        }
                        leaves.into_iter().find(|id| ws.views.contains_key(id))
                    });
                ws.tabs.push(TabPage {
                    id: tab.id,
                    root_split: tab.root_split.clone(),
                    active_view,
                });
            }
            ws.next_tab_id = max_tab_id.saturating_add(1);
            ws.active_tab = session.active_tab.min(ws.tabs.len().saturating_sub(1));
        }
        Ok(ws)
    }

    fn alloc_view(&mut self, buffer_id: BufferId) -> ViewId {
        let id = ViewId(self.next_view_id);
        self.next_view_id = self.next_view_id.saturating_add(1);
        self.views.insert(id, ViewState::new(id, buffer_id));
        id
    }

    fn alloc_tab_id(&mut self) -> TabId {
        let id = TabId(self.next_tab_id);
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        id
    }

    fn set_current_tab_single_view(&mut self, view_id: ViewId) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.root_split = Some(SplitNode::Leaf { view_id });
            tab.active_view = Some(view_id);
        } else {
            let id = self.alloc_tab_id();
            self.tabs.push(TabPage {
                id,
                root_split: Some(SplitNode::Leaf { view_id }),
                active_view: Some(view_id),
            });
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
    }

    fn tab_index_for_view(&self, view_id: ViewId) -> Option<usize> {
        self.tabs.iter().position(|tab| {
            tab.active_view == Some(view_id)
                || tab
                    .root_split
                    .as_ref()
                    .is_some_and(|root| root.contains_leaf(view_id))
        })
    }

    fn remove_tab_views(&mut self, tab: &TabPage) {
        if let Some(root) = &tab.root_split {
            let mut leaves = Vec::new();
            root.collect_leaves(&mut leaves);
            for vid in leaves {
                self.views.remove(&vid);
            }
        }
        if let Some(vid) = tab.active_view {
            self.views.remove(&vid);
        }
    }

    /// Extract non-empty selected text from the active view's buffer, joined by `"\n"`.
    #[must_use]
    pub fn active_selected_text(&self) -> Option<String> {
        let view = self.active_view()?;
        let buf = self.buffer(view.buffer_id)?;
        let segments = view.selections().extract_segments(buf);
        if segments.is_empty() {
            None
        } else {
            Some(segments.join("\n"))
        }
    }
}

fn assign_view_buffer(view: &mut ViewState, buffer: &Buffer) {
    view.buffer_id = buffer.id();
    view.set_selections(SelectionSet::default(), buffer);
    view.clear_folds();
    view.clear_virtual_lines();
    view.viewport.scroll_line = 0;
    view.viewport.scroll_col = 0;
}
