// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Capture the navigation target before leaving the terminal thread.

use super::{TuiState, WorkspaceTab};
use vapor_proto::{ForumPageCursor, ViewNode, WorkspacePage};

#[derive(Clone, PartialEq, Eq)]
pub enum Destination {
    Forum {
        project: String,
        thread: Option<String>,
        cursor: Option<ForumPageCursor>,
    },
    Catalog(Option<String>),
    Page(Option<String>, WorkspacePage),
}

impl Destination {
    const FORUM_LOADING: &str = "Loading Forum…";
    const CATALOG_LOADING: &str = "Loading workspace pages…";

    pub fn clear_loading(&self, state: &mut TuiState) {
        let loading = match self {
            Self::Forum { .. } => Self::FORUM_LOADING,
            Self::Catalog(_) => Self::CATALOG_LOADING,
            Self::Page(..) => return,
        };
        if state.status_message.as_deref() == Some(loading) {
            state.status_message = None;
        }
    }

    pub fn forum(state: &mut TuiState) -> Self {
        // Keep scroll position for a refresh of this exact page. An outgoing
        // page must no longer accept a buffered click or page-down.
        let same = match state.forum_page() {
            Some(ViewNode::ThreadView {
                thread_id, start, ..
            }) => {
                Some(thread_id) == state.forum_thread.as_ref()
                    && start.as_ref() == state.forum_cursor()
            }
            Some(ViewNode::SectionList { .. }) => state.forum_thread.is_none(),
            _ => false,
        };
        if !same {
            state.frame.borrow_mut().clear();
            state.forum_view = None;
            state.forum = None;
            state.forum_index = Default::default();
            state.status_message = Some(Self::FORUM_LOADING.into());
        }
        Self::Forum {
            project: state.forum_project().to_owned(),
            thread: state.forum_thread.clone(),
            cursor: state.forum_cursor().cloned(),
        }
    }

    pub fn catalog(state: &mut TuiState, host: Option<String>) -> Self {
        state.frame.borrow_mut().clear();
        state.page_host.clone_from(&host);
        state.workspace_pages.clear();
        state.plugins.clear();
        state.workspace_page = None;
        state.page_link = None;
        state.status_message = Some(Self::CATALOG_LOADING.into());
        Self::Catalog(host)
    }

    pub fn page(state: &mut TuiState, page: WorkspacePage) -> Self {
        state.frame.borrow_mut().clear();
        state.page_link = None;
        state.page_scroll.set(0);
        // Esc can leave the reader while its contents are still on the way.
        state.workspace_page = Some((
            page.clone(),
            ViewNode::StatusBanner {
                tone: "info".into(),
                message: "Loading page…".into(),
            },
        ));
        Self::Page(state.page_host.clone(), page)
    }

    pub fn current(&self, state: &TuiState) -> bool {
        match self {
            Self::Forum {
                project,
                thread,
                cursor,
            } => {
                state.workspace == WorkspaceTab::Forum
                    && project == state.forum_project()
                    && thread == &state.forum_thread
                    && cursor.as_ref() == state.forum_cursor()
            }
            Self::Catalog(host) => {
                state.workspace == WorkspaceTab::Plugins
                    && &state.page_host == host
                    && state.workspace_page.is_none()
            }
            Self::Page(host, page) => {
                state.workspace == WorkspaceTab::Plugins
                    && &state.page_host == host
                    && state
                        .workspace_page
                        .as_ref()
                        .is_some_and(|(shown, _)| shown == page)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::TuiAction;
    use crossterm::event::KeyCode;
    use vapor_proto::{ViewListItem, ViewSection};

    fn state(tab: char) -> TuiState {
        let mut state = TuiState::new(
            Default::default(),
            crate::GraphicsMode::UnicodeTruecolor,
            "",
            "",
        );
        state.handle_key(KeyCode::Char(tab));
        state
    }

    #[test]
    fn finishing_navigation_only_clears_its_own_notice() {
        let mut state = state('3');
        let forum = Destination::forum(&mut state);
        assert!(state.status_message.is_some());
        forum.clear_loading(&mut state);
        assert!(state.status_message.is_none());
        let catalog = Destination::catalog(&mut state, None);
        forum.clear_loading(&mut state);
        assert_eq!(
            state.status_message.as_deref(),
            Some(Destination::CATALOG_LOADING)
        );
        state.status_message = Some("Launch rejected".into());
        catalog.clear_loading(&mut state);
        assert_eq!(state.status_message.as_deref(), Some("Launch rejected"));
    }

    #[test]
    fn forum_drops_old_cursors_and_keeps_the_thread_selected_after_reordering() {
        let mut state = state('3');
        state.set_forum_page(Some(ViewNode::ThreadView {
            thread_id: "two".into(),
            title: "Title".into(),
            status: "open".into(),
            posts: vec![],
            start: None,
            next: None,
        }));
        let first = Destination::forum(&mut state);
        assert!(first.current(&state));
        state.forum_cursors.push(ForumPageCursor {
            post: "post".into(),
            offset: 4,
        });
        let second = Destination::forum(&mut state);
        assert!(!first.current(&state));
        assert!(state.forum_page().is_none());
        assert_eq!(state.handle_key(KeyCode::Esc), Some(TuiAction::LoadForum));
        let index = Destination::forum(&mut state);
        assert!(!second.current(&state));
        assert!(index.current(&state));
        state.set_forum_page(Some(ViewNode::SectionList {
            sections: vec![ViewSection {
                id: "threads".into(),
                title: "Threads".into(),
                badge: None,
                items: ["one", "two"]
                    .map(|id| ViewListItem {
                        id: id.into(),
                        title: id.into(),
                        subtitle: None,
                        badge: None,
                        accent_hex: None,
                    })
                    .into(),
            }],
        }));
        assert_eq!(state.forum_selection, 1);
        state.handle_key(KeyCode::Char('1'));
        assert!(!index.current(&state));
    }

    #[test]
    fn plugin_replies_require_the_same_host_page_and_workspace() {
        let mut state = state('4');
        let catalog = Destination::catalog(&mut state, Some("mac".into()));
        assert!(catalog.current(&state));
        let page = WorkspacePage {
            id: "draft".into(),
            title: "Draft".into(),
            plugin_id: "example".into(),
        };
        let reading = Destination::page(&mut state, page.clone());
        assert!(!catalog.current(&state));
        assert!(reading.current(&state));
        assert_eq!(state.handle_key(KeyCode::Esc), Some(TuiAction::LoadPlugins));
        assert!(!reading.current(&state));
        let other = Destination::catalog(&mut state, Some("studio".into()));
        assert!(!catalog.current(&state));
        assert!(other.current(&state));
        let next = Destination::page(&mut state, page);
        assert!(!reading.current(&state));
        assert!(next.current(&state));
        state.handle_key(KeyCode::Char('1'));
        assert!(!next.current(&state));
    }
}
