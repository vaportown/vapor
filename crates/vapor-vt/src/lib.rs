// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Minimal 2D VT screen, provider screen classifiers, and the OSC 7501 status protocol codec.

pub mod account_copy;
mod added_folder;
mod antigravity_screen;
pub mod approval;
pub mod classify;
mod claude_question;
mod claude_screen;
mod codex_screen;
mod dialog;
mod dock;
pub mod folder_question;
mod grok_screen;
pub use grok_screen::permission_mode as grok_permission_mode;
mod imports_question;
mod menu_end;
pub mod osc7501;
mod panel;
pub mod question;
mod resume_question;
mod rows;
pub mod samples;
pub mod screen;
mod side_question;
mod startup;
mod terminal_input;
mod undrawn;

pub use account_copy::{
    AccountCopyQuestion, AccountCopyStage, read_account_copy_question,
    read_account_copy_question_lines,
};
pub use added_folder::{AddedFolder, read_added_folder};
pub use approval::{
    ApprovalKind, ApprovalRequest, CodexApprovalContext, codex_request_rows, read_approval_request,
    read_approval_request_lines,
};
pub use classify::{
    AntigravityState, ClaudeCodeState, CodexState, GrokState, LimitMenu, LimitedModel, PromptEcho,
    ProviderKind, ScreenClassification, antigravity_gemini_editor, antigravity_limit_id,
    antigravity_limit_started, antigravity_retry_interrupted, classify, classify_antigravity,
    classify_antigravity_lines, classify_claude_code, classify_claude_code_lines, classify_codex,
    classify_codex_lines, classify_lines, claude_limited_model, claude_limited_model_lines,
    client_rows, has_empty_working_composer, has_empty_working_composer_lines, offers_paid_usage,
    offers_paid_usage_lines, prompt_echo, prompt_echo_while_working, read_claude_limit_menu,
    shows_draft, shows_draft_lines,
};
pub use claude_screen::{ClaudeLimitNotice, claude_limit_in_history, claude_progress_row};
pub use codex_screen::{
    CodexEditor, CodexLimitNotice, codex_dialog_visible, codex_editor, codex_editor_at_width,
    codex_holds_messages, codex_limit_in_history, codex_limit_in_history_at_width,
    codex_limit_notices_at_width, codex_logo_frame, codex_model_change_lines, codex_model_offer,
    codex_recap_card_lines, codex_reply_ambiguous, codex_working_session,
};
pub use dialog::{ClientDialog, ClientPrompts, client_dialog_lines, client_prompts};
pub use dock::{Dock, give_back, rows_below_cursor};
pub use folder_question::{
    FolderQuestion, FolderStep, read_folder_question, read_folder_question_lines,
    trust_can_be_declined,
};
pub use imports_question::{ImportsQuestion, read_imports_question};
pub use menu_end::menu_waits;
pub use osc7501::{
    BlockedKind, CAPABILITY_REPLY, ProgramStatus, StatusFrame, StatusReport, VAPOR_APP_NAME,
    encode_osc_7501, encode_status_report, parse_osc_7501_payload, sanitize_osc_message,
};
pub use panel::{ClaudePanel, claude_panel, claude_reported_panel};
pub use resume_question::{ResumeQuestion, read_resume_question};
pub use screen::{UnreadControl, VtScreen};
pub use side_question::claude_side_question_open;
pub use startup::{StartupPage, StartupScreen, read_startup};
pub use terminal_input::{InputJoiner, TerminalInput, terminal_inputs};
pub use undrawn::Undrawn;
