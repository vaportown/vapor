// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

(() => {
  "use strict";
  const el = id => document.getElementById(id);
  const offline = Object.hasOwn(window, "FIELD_SNAPSHOT");
  const narrow = matchMedia("(max-width: 760px)");
  const kinds = { decision: "Decision", work: "Reservation", note: "Note" };
  const input = el("search");
  const list = el("list");
  const detail = el("detail");
  const date = seconds => new Date(seconds * 1000).toLocaleString(undefined, {
    year: "numeric", month: "short", day: "numeric", hour: "numeric", minute: "2-digit"
  });

  let board, records, current, results, selected, request, timer;
  let filter = "", refreshing = false, stale = false;
  const query = () => input.value.trim();
  function node(tag, text, className) {
    const n = document.createElement(tag);
    if (text != null) n.textContent = text;
    if (className) n.className = className;
    return n;
  }
  function button(text, fn, className) {
    const b = node("button", text, className);
    b.onclick = fn;
    return b;
  }
  function problem(message) {
    el("notice").replaceChildren(message);
    if (!offline) {
      const retry = button("Retry", load);
      retry.id = "retry";
      el("notice").append(retry);
    }
  }
  function byline(entry) {
    return [entry.author, date(entry.at)].filter(Boolean).join(" · ");
  }
  function kind(entry, full = false) {
    let name = kinds[entry.kind];
    if (full && entry.kind === "decision") name = "Current decision";
    if (full && entry.kind === "work") name = "Active reservation";
    return node("span", name, "kind " + entry.kind);
  }
  function row(entry, action) {
    const b = button("", action, "row");
    const head = node("span", "", "bar");
    head.append(kind(entry), node("span", entry.file || entry.author, "path"));
    b.append(head, node("span", entry.topic, "topic"), node("span", entry.text, "excerpt"));
    return b;
  }
  function copyControl(target, label) {
    const copy = button(label, async () => {
      try {
        await navigator.clipboard.writeText(target.textContent);
        copy.textContent = "Copied";
      } catch {
        if (!target.isConnected) return;
        window.getSelection().selectAllChildren(target);
        copy.textContent = "Use Copy";
      }
      setTimeout(() => { copy.textContent = label; }, 2200);
    }, "copy");
    copy.setAttribute("aria-live", "polite");
    return copy;
  }
  function metadata(entry) {
    const dl = node("dl");
    function add(label, value) {
      if (value) dl.append(node("dt", label), node("dd", value));
    }
    add("File", entry.file);
    add("Writer", entry.author);
    add("Recorded", date(entry.at));
    if (entry.source) {
      // A reference can point outside this computer. Reading never opens it.
      const source = node("span", entry.source);
      const dd = node("dd");
      dd.append(source, copyControl(source, "Copy source"));
      dl.append(node("dt", "Source"), dd);
    }
    if (entry.expires) add("Reserved until", date(entry.expires));
    return dl;
  }
  function previous(entry) {
    const box = node("details");
    const seen = new Set([entry.id]);
    let older = entry;
    while (older.replaces && !seen.has(older.replaces)) {
      older = records.get(older.replaces);
      if (!older || older.kind !== "decision" || older.topic !== entry.topic) break;
      seen.add(older.id);
      const line = node("p");
      line.append(node("span", "Replaced · " + byline(older), "by"), older.text);
      if (older.source) line.append(node("span", older.source, "by source"));
      box.append(line);
    }
    const total = seen.size - 1;
    if (total) {
      box.prepend(node("summary", total === 1 ? "Previous decision" : `${total} previous decisions`));
      detail.append(box);
    }
  }
  function show(entry) {
    selected = entry;
    el("reader").hidden = !entry;
    detail.replaceChildren();
    if (!entry) return;
    const head = node("div", "", "bar");
    const answer = node("p", entry.text, "answer");
    head.append(kind(entry, true), copyControl(answer, "Copy text"));
    detail.append(head, node("h3", entry.topic), answer, metadata(entry));
    previous(entry);
    const check = board.checks?.find(c => c.topic === entry.topic);
    if (check && entry.kind === "decision") {
      const section = node("section");
      section.append(node("h4", "Upload replay · " + check.state), node("p", check.claim),
        node("p", check.counterexample), node("p", "Control · " + check.control));
      const list = node("ol");
      for (const attempt of check.attempts) {
        const item = node("li", attempt.revision.slice(0, 10) + " · " + attempt.outcome);
        if (attempt.failure) item.append(node("span", attempt.failure, "by"));
        list.append(item);
      }
      section.append(list, node("p", "Standalone results can guide a review. A mission requires a separate terminal replay.", "by"));
      detail.append(section);
    }
    const related = current.filter(other => other !== entry &&
      (other.topic === entry.topic || (entry.file && entry.file === other.file)));
    related.sort((a, b) => (b.topic === entry.topic) - (a.topic === entry.topic));
    if (related.length) {
      const section = node("section");
      section.append(node("h4", "Same topic or file"));
      for (const other of related) section.append(row(other, () => {
        if (!results.includes(other)) reset();
        openEntry(other);
      }));
      detail.append(section);
    }
    el("reader").scrollTop = 0;
    for (const child of list.children) {
      child.tabIndex = child.dataset.id === entry.id ? 0 : -1;
      if (child.dataset.id === entry.id) child.setAttribute("aria-current", "true");
      else child.removeAttribute("aria-current");
    }
  }
  function openEntry(entry) {
    show(entry);
    if (narrow.matches && !history.state?.fieldDetail) {
      history.pushState({ fieldDetail: true }, "");
    }
    document.body.classList.add("reading");
    detail.focus({ preventScroll: true });
    if (narrow.matches) window.scrollTo(0, 0);
    else list.querySelector("[aria-current]")?.scrollIntoView({ block: "nearest" });
  }
  function returnToList() {
    document.body.classList.remove("reading");
    const active = list.querySelector("[aria-current]");
    (active || input).focus();
  }
  function back() {
    if (history.state?.fieldDetail) history.back();
    else returnToList();
  }
  el("back").onclick = back;
  window.addEventListener("popstate", () => {
    if (history.state?.fieldDetail && selected) openEntry(selected);
    else returnToList();
  });

  function render(ordered, mode, keep) {
    results = filter ? ordered.filter(r => r.kind === filter) : ordered;
    el("reset").hidden = !filter && !query();
    el("count").textContent = results.length + (results.length === 1 ? " record" : " records") +
      (mode ? " · " + mode : "");
    const rows = results.map(entry => {
      const b = row(entry, () => openEntry(entry));
      b.dataset.id = entry.id;
      return b;
    });
    if (!rows.length) rows.push(node("p", current.length ?
      "No records match these filters." : "This project has no current records."));
    list.replaceChildren(...rows);
    list.scrollTop = 0;
    show(results.find(r => r.id === keep) || results[0]);
    if (keep) list.querySelector("[aria-current]")?.scrollIntoView({ block: "nearest" });
  }
  function reset() {
    input.value = "";
    filter = "";
    search();
  }
  function cancel() {
    clearTimeout(timer);
    request?.abort();
  }
  async function get(path, signal) {
    const timeout = AbortSignal.timeout(10000);
    const response = await fetch(path, { cache: "no-store", signal: signal ? AbortSignal.any([timeout, signal]) : timeout });
    if (!response.ok) throw new Error();
    return response.json();
  }
  function search(keep) {
    cancel();
    document.body.classList.remove("reading");
    for (const b of el("filters").children) b.setAttribute("aria-pressed", b.value === filter);
    if (refreshing || !board) return;
    if (!stale) el("notice").replaceChildren();
    const q = query();
    if (!q) return render(current, filter ? "" : "Decisions first", keep);
    if (new TextEncoder().encode(q).length > 512) {
      render([], "");
      list.replaceChildren(node("p", "Shorten your search to 512 bytes or fewer."));
      return;
    }
    if (offline || stale) {
      const words = q.toLowerCase().split(/\s+/);
      const matches = current.filter(entry => {
        const line = [entry.topic, entry.file, entry.text, entry.source].join(" ").toLowerCase();
        return words.every(word => line.includes(word));
      });
      // A note can quote an old rule. Keep the decision beside that note.
      const topics = new Set(matches.filter(r => r.kind === "note").map(r => r.topic));
      const found = new Set(matches);
      return render(current.filter(r => found.has(r) ||
        (r.kind === "decision" && topics.has(r.topic))), "Text and topics", keep);
    }
    results = [];
    list.replaceChildren();
    show(null);
    el("count").textContent = "Searching…";
    el("reset").hidden = false;
    const { signal } = request = new AbortController();
    timer = setTimeout(async () => {
      try {
        const response = await get("/api/search?q=" + encodeURIComponent(q), signal);
        if (signal.aborted) return;
        const active = new Map(current.map(entry => [entry.id, entry]));
        if (response.workspace_id !== board.workspace_id || response.board !== board.board ||
            response.revision !== board.revision || !Array.isArray(response.ids) ||
            !response.ids.every(id => active.has(id))) {
          el("count").textContent = "Results unavailable";
          return problem("Results differ from this snapshot. Refresh Field to search again.");
        }
        const matches = Array.from(new Set(response.ids), id => active.get(id));
        render(matches, response.mode === "hybrid" ? "Text and meaning" : "Text search", keep);
      } catch {
        if (signal.aborted) return;
        el("count").textContent = "Search unavailable";
        problem("Field couldn’t retrieve results. Retry the search or reset filters to browse.");
      }
    }, 140);
  }
  for (const [value, label] of [["", "All"], ["decision", "Decisions"], ["work", "Reservations"], ["note", "Notes"]]) {
    const b = button(label, () => { filter = value; search(); });
    b.value = value;
    el("filters").append(b);
  }
  el("reset").onclick = () => { reset(); input.focus(); };
  input.oninput = () => search();
  el("refresh").onclick = load;
  document.addEventListener("keydown", e => {
    if (!board || e.isComposing || e.metaKey || e.altKey || e.ctrlKey) return;
    const reading = document.body.classList.contains("reading");
    if (e.key === "/" && e.target !== input) {
      e.preventDefault();
      document.body.classList.remove("reading");
      input.focus();
      input.select();
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (reading) back();
      else if (query() || filter) { reset(); input.focus(); }
      else input.blur();
    } else if (e.key === "Enter" && e.target === input && selected) {
      openEntry(selected);
    } else if (["ArrowUp", "ArrowDown"].includes(e.key) && results.length &&
               !(reading && narrow.matches)) {
      e.preventDefault();
      const index = results.indexOf(selected);
      const step = e.key === "ArrowDown" ? 1 : -1;
      const next = e.target === input ? 0 : Math.max(0, Math.min(results.length - 1, index + step));
      show(results[next]);
      list.children[next].focus();
    }
  });

  async function load() {
    cancel();
    refreshing = true;
    el("refresh").disabled = true;
    el("notice").textContent = "Loading Field…";
    try {
      const data = offline ? window.FIELD_SNAPSHOT : await get("/api/field");
      if (!data.board || !Number.isFinite(data.as_of) || !Array.isArray(data.entries) ||
          !data.entries.every(r => typeof r.id === "string" && Object.hasOwn(kinds, r.kind) &&
            typeof r.topic === "string" && typeof r.text === "string" && Number.isFinite(r.at))) {
        throw new Error();
      }
      const index = new Map(data.entries.map(r => [r.id, r]));
      if (index.size !== data.entries.length) throw new Error();
      board = data;
      records = index;
      // Reservations and decisions describe the captured board, including in a saved HTML file.
      current = data.entries.filter(r => r.ended == null && (r.expires == null || r.expires > data.as_of));
      const activeFiles = new Set(current.filter(r => r.kind === "work" && r.file).map(r => r.file));
      current.sort((a, b) => (a.kind !== "decision") - (b.kind !== "decision") ||
        activeFiles.has(b.file) - activeFiles.has(a.file) || !!b.replaces - !!a.replaces || b.at - a.at);
      stale = false;
      el("workspace").textContent = data.workspace;
      el("project").textContent = data.project;
      el("asof").textContent = "Snapshot · " + date(data.as_of);
      el("notice").replaceChildren();
      el("panes").hidden = false;
      el("refresh").hidden = offline;
    } catch {
      stale = true;
      problem(board ? "Field couldn’t refresh. You’re browsing the saved snapshot." :
        offline ? "Field couldn’t read this export. Generate a new snapshot." :
          "Field couldn’t load this project. Check the local service and retry.");
    } finally {
      refreshing = false;
      el("refresh").disabled = false;
      if (board) search(selected?.id);
    }
  }
  load();
})();
