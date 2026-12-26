use std::collections::VecDeque;

use crate::domain::DomainPatch;

pub const MAX_UNDO_STEPS: usize = 50;

#[derive(Debug, Clone)]
pub struct UndoEntry {
    pub label: String,
    pub patch: DomainPatch,
}

#[derive(Debug, Default)]
pub struct UndoStack {
    undo: VecDeque<UndoEntry>,
    redo: Vec<UndoEntry>,
    max_steps: usize,
}

impl UndoStack {
    pub fn new(max_steps: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            max_steps: max_steps.max(1),
        }
    }

    pub fn push(&mut self, label: impl Into<String>, patch: DomainPatch) {
        if patch.is_empty() {
            return;
        }
        self.redo.clear();
        if self.undo.len() >= self.max_steps {
            self.undo.pop_front();
        }
        self.undo.push_back(UndoEntry {
            label: label.into(),
            patch,
        });
    }

    pub fn pop_undo(&mut self) -> Option<UndoEntry> {
        self.undo.pop_back()
    }

    pub fn push_redo(&mut self, entry: UndoEntry) {
        self.redo.push(entry);
    }

    pub fn pop_redo(&mut self) -> Option<UndoEntry> {
        self.redo.pop()
    }

    pub fn push_undo_without_clearing_redo(&mut self, entry: UndoEntry) {
        if self.undo.len() >= self.max_steps {
            self.undo.pop_front();
        }
        self.undo.push_back(entry);
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.back().map(|e| e.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|e| e.label.as_str())
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}
