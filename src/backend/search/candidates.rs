use super::{
    session::{ROW_LIMIT, new_token},
    tokens::RowTokens,
};
use crate::{
    error::AppError,
    qobuz::search::{Kind, Page, Row},
};
use std::{
    collections::HashMap,
    ops::{Index, IndexMut},
    sync::Arc,
};

#[derive(Clone)]
pub(super) struct IndexedRow {
    pub(super) row: Arc<Row>,
    pub(super) tokens: RowTokens,
    pub(super) parent_tokens: Option<Box<RowTokens>>,
}

impl IndexedRow {
    pub(super) fn new(row: Row) -> Self {
        let tokens = RowTokens::new(&row);
        let parent_tokens = row.parent.as_deref().map(RowTokens::new).map(Box::new);
        Self {
            row: Arc::new(row),
            tokens,
            parent_tokens,
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Candidates {
    pub(super) rows: HashMap<String, Arc<IndexedRow>>,
    pub(super) offset: usize,
    pub(super) total: Option<usize>,
    pub(super) cursor: Option<String>,
    pub(super) error: Option<AppError>,
    pub(super) last_page: Vec<Option<String>>,
    pub(super) limited: bool,
}

impl Candidates {
    pub(super) fn push(&mut self, page: Page) {
        self.error = None;
        self.total = page.total.or(self.total);
        if page.length == 0 || page.ids == self.last_page || page.offset != self.offset {
            self.cursor = None;
            return;
        }
        self.last_page = page.ids;
        for row in page.rows {
            if self.rows.len() < ROW_LIMIT || self.rows.contains_key(&row.key.id) {
                self.insert_row(row);
            } else {
                self.limited = true;
            }
        }
        self.offset = page.offset + page.length;
        let has_more = self.total.is_none_or(|total| self.offset < total);
        self.limited |= has_more && self.offset >= ROW_LIMIT;
        self.cursor = (has_more && !self.limited).then(new_token);
    }

    pub(super) fn insert_row(&mut self, row: Row) {
        self.rows
            .insert(row.key.id.clone(), Arc::new(IndexedRow::new(row)));
    }

    pub(super) fn fail(&mut self, error: AppError) {
        self.error = Some(error);
    }
}

#[derive(Clone, Default)]
pub(super) struct Groups([Candidates; 3]);

impl Groups {
    #[cfg(test)]
    pub(super) fn get_mut(&mut self, kind: &Kind) -> Option<&mut Candidates> {
        Some(&mut self.0[kind.index()])
    }

    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut Candidates> {
        self.0.iter_mut()
    }
}

impl Index<&Kind> for Groups {
    type Output = Candidates;

    fn index(&self, kind: &Kind) -> &Self::Output {
        &self.0[kind.index()]
    }
}

impl IndexMut<&Kind> for Groups {
    fn index_mut(&mut self, kind: &Kind) -> &mut Self::Output {
        &mut self.0[kind.index()]
    }
}

#[derive(Clone)]
pub(super) struct Detail {
    pub(super) row: Arc<IndexedRow>,
    pub(super) pages: Candidates,
}

impl Detail {
    pub(super) fn new(row: Row, pages: Candidates) -> Self {
        Self {
            row: Arc::new(IndexedRow::new(row)),
            pages,
        }
    }
}
