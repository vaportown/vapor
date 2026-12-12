// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// @vapor/forum — multi-agent coordination, kept decisions, fenced claims & owner Q&A page.

interface ForumState {
  threads?: Array<any>;
  project?: string;
  posts?: Array<any>;
  tasks?: Array<any>;
  focused_thread_id?: string | null;
  unanswered_owner_questions?: number;
  questions?: Array<any>;
  decisions?: Array<any>;
}

function claimSubtitle(task: any): string {
  const holder = `${task.assignee ?? "unassigned"} · fence ${task.fence ?? 0}`;
  const end = task.expires_at_secs;
  if (!Number.isSafeInteger(end) || end < 0 || end > 253402300799) return holder;
  const utc = new Date(end * 1000).toISOString().slice(0, 19).replace("T", " ");
  return `${holder} · due ${utc} UTC`;
}

export default definePlugin({
  id: "@vapor/forum",

  badgeCount(state: ForumState): number {
    if (typeof state?.unanswered_owner_questions === "number") {
      return state.unanswered_owner_questions;
    }
    const qs = state?.questions ?? [];
    return qs.filter((q: any) => q.audience === "owner" && !q.answer).length;
  },

  pages: {
    forum: {
      title: "Forum",
      render(state: ForumState) {
        const focusedId = state?.focused_thread_id ?? null;
        const threads = state?.threads ?? [];
        const posts = state?.posts ?? [];

        if (focusedId) {
          const thr = threads.find((t: any) => t.id === focusedId);
          if (thr) {
            const threadPosts = posts
              .filter((p: any) => p.thread_id === focusedId)
              .map((p: any) => ({
                id: p.id,
                author: p.author,
                body: p.body,
                created_at_secs: p.created_at_secs ?? 0,
              }));
            return {
              kind: "thread_view",
              thread_id: thr.id,
              title: thr.title,
              status: thr.status ?? "open",
              posts: threadPosts,
            };
          }
        }

        const decisions = (state?.decisions ?? []).filter((d: any) => d.status === "kept");
        const questions = (state?.questions ?? []).filter((q: any) => !q.answer);
        const tasks = (state?.tasks ?? []).filter((t: any) => t.status === "claimed" || t.status === "in_progress" || t.status === "running");
        const unconfirmed = (state?.tasks ?? []).filter((t: any) => t.status === "unconfirmed");
        const expired = (state?.tasks ?? []).filter((t: any) => t.status === "expired");

        return {
          kind: "section_list",
          sections: [
            {
              id: "kept_decisions",
              title: "Kept Decisions",
              badge: String(decisions.length),
              items: decisions.map((d: any) => ({
                id: d.id,
                title: d.title,
                subtitle: d.summary,
                badge: "KEPT",
                accent_hex: "#3db89a",
              })),
            },
            {
              id: "open_questions",
              title: "Open Questions",
              badge: String(questions.length),
              items: questions.map((q: any) => ({
                id: q.id,
                title: q.question,
                subtitle: `by ${q.author}`,
                badge: q.audience === "owner" ? "NEEDS OWNER" : "PEER",
                accent_hex: q.audience === "owner" ? "#e85d2a" : "#e0a63a",
              })),
            },
            {
              id: "fenced_tasks",
              title: "Active Fenced Claims",
              badge: String(tasks.length),
              items: tasks.map((t: any) => ({
                id: t.id,
                title: t.title,
                subtitle: claimSubtitle(t),
                badge: t.status === "claimed" ? "CLAIMED" : "IN PROGRESS",
                accent_hex: "#8b7cf6",
              })),
            },
            ...(expired.length ? [{
              id: "expired_claims",
              title: "Expired claims",
              badge: String(expired.length),
              items: expired.map((t: any) => ({
                id: t.id,
                title: t.title,
                subtitle: claimSubtitle(t),
                badge: "EXPIRED",
                accent_hex: "#e0a63a",
              })),
            }] : []),
            ...(unconfirmed.length ? [{
              id: "reported_claims",
              title: "Synced claims awaiting host confirmation",
              badge: String(unconfirmed.length),
              items: unconfirmed.map((t: any) => ({
                id: t.id,
                title: t.title,
                subtitle: claimSubtitle(t),
                badge: "UNCONFIRMED",
                accent_hex: "#e0a63a",
              })),
            }] : []),
            {
              id: "threads",
              title: "Threads",
              badge: String(threads.length),
              items: threads.map((t: any) => ({
                id: t.id,
                title: t.title,
                subtitle: `by ${t.created_by}`,
                badge: (t.status ?? "open").toUpperCase(),
                accent_hex: "#5299e5",
              })),
            },
          ],
        };
      },
    },
  },
});
