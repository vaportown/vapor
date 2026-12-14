// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// Embedded in the provider adapter. The Diocles installation owns account configuration,
// qualification, authentication, quota and process custody. Never read native auth files.
import { isDeepStrictEqual } from "node:util";
import { setTimeout as delay } from "node:timers/promises";
import { spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { existsSync, realpathSync, statSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { pathToFileURL } from "node:url";

const [op, home, key, vapor, ...args] = process.argv.slice(1);
const denied = (reason) => {
  throw Object.assign(new Error(reason), { reason });
};
const reasons = new Set([
  "unavailable",
  "other_machine",
  "qualification_expired",
  "needs_reconciliation",
  "busy",
  "quota_limited",
  "reserve_held",
  "ready",
]);
const report = (value) => process.stdout.write(JSON.stringify(value));
const sha = (s) => typeof s === "string" && /^[a-f0-9]{64}$/.test(s);
function trusted(entry) {
  const path = realpathSync(entry),
    meta = statSync(path);
  if (
    !meta.isFile() ||
    meta.mode & 0o022 ||
    ![process.getuid(), 0].includes(meta.uid)
  )
    denied("unavailable");
  return path;
}
const bindingFields = [
  "id", "profileKey", "accountKey", "lockDir", "home", "sqliteHome", "controlHome",
  "controlSqliteHome", "cwd", "executable", "version",
];
const sameBinding = (a, b) => bindingFields.every((field) => a[field] === b[field]);
const noop = () => {};
// Only the official reader owns the client and its process group. Let it collect
// the child and finalize the receipt even if Vapor stops waiting for a result.
const observer = ["observe", "qualify"].includes(op) ? new AbortController() : null;
const cancel = () => observer?.abort();
const watchParent = observer && vapor === "--watch-parent";
if (observer) {
  process.once("SIGTERM", cancel);
  process.once("SIGHUP", cancel);
  if (watchParent) process.stdin.once("end", cancel).resume();
}
const readBudget = observer ? setTimeout(cancel, op === "observe" ? 25_000 : 60_000) : null;
readBudget?.unref();
async function run() {
  const bin = [
    join(home, ".local/bin/oh"),
    join(home, ".local/bin/diocles"),
    "/opt/homebrew/bin/oh",
    "/opt/homebrew/bin/diocles",
    "/usr/local/bin/oh",
    "/usr/local/bin/diocles",
    "/usr/bin/oh",
    "/usr/bin/diocles",
  ].find(existsSync);
  if (!bin) denied("unavailable");
  const root = join(dirname(dirname(trusted(bin))), "src");
  const module = (name) =>
    import(pathToFileURL(trusted(join(root, name + ".mjs"))));
  // Diocles chooses the current OH authority, including on hosts that still
  // retain a separate legacy copy. Pin its choice across this admission.
  const manager = await module("config");
  const configPath = manager.configPath();
  if (![join(home, ".config/oh/config.json"), join(home, ".config/diocles/config.json")].includes(configPath))
    denied("unavailable");
  const load = () => {
    if (manager.configPath() !== configPath) denied("unavailable");
    return manager.loadConfig(configPath);
  };
  const cfg = await load();
  if (
    cfg.localCodex?.enabled !== true ||
    cfg.device?.id !== cfg.localCodex.authorityDeviceId
  ) {
    if (op === "inventory") return report([]);
    denied("unavailable");
  }
  const [profiles, policy, capacity, sessions, files] = await Promise.all(
    [
      "codex-profiles",
      "account-policy",
      "local-codex-capacity",
      "managed-sessions",
      "files",
    ].map(module),
  );
  const getPool = (config = cfg) =>
    capacity.localCodexCapacity(config, Date.now(), { refresh: false });
  let pool = await getPool();
  async function inspect(p, readQualification = profiles.inspectCodexProfileQualification) {
    const homes = profiles.codexProfileHomes(cfg, p.id);
    const profileKey = basename(dirname(homes.work.home));
    if (!sha(profileKey)) denied("unavailable");
    let qualification,
      reason = "unavailable";
    if (!policy.accountAllowedHere(cfg, "codex", p.id))
      reason = "other_machine";
    else
      try {
        qualification = await readQualification({
          config: cfg,
          id: p.id,
        });
        const row = pool?.accounts?.find((a) => a.id === p.id);
        // Keep restrictions shared by aliases ahead of faults local to this folder.
        if (row?.quotaLimited || row?.state === "cooldown")
          reason = "quota_limited";
        else if (pool?.holdBack) reason = "reserve_held";
        else if (qualification.busy) reason = "busy";
        else if (qualification.custody === "needs_reconciliation")
          reason = "needs_reconciliation";
        else {
          const sessionProfile = {
            ...qualification,
            id: p.id,
            profileKey,
            accountKey: qualification.accountKey ?? null,
            lockDir:
              qualification.lockDir ??
              homes.work.lockDir ??
              join(dirname(homes.work.home), "runtime"),
          };
          const managed =
            typeof sessions?.managedSessions === "function"
              ? await sessions.managedSessions(sessionProfile)
              : null;
          if (managed?.open?.length) reason = "needs_reconciliation";
          else if (!qualification.qualified) reason = "qualification_expired";
          else if (row?.usable === true && qualification.custody === "available")
            reason = "ready";
        }
      } catch (error) {
        if (error?.reason === "profile_busy" || error?.code === "ELOCKED") reason = "busy";
        if (error?.reason === "profile_quarantined") reason = "needs_reconciliation";
      }
    return {
      profile_key: profileKey,
      label: p.email,
      ready: reason === "ready",
      reason,
      identity: qualification?.accountKey || null,
    };
  }
  if (op === "inventory") {
    const records = [];
    for (const profile of cfg.localCodex.profiles) records.push(await inspect(profile));
    return report(records);
  }
  if (!sha(key)) denied("unavailable");
  const p = cfg.localCodex.profiles.find((candidate) =>
    basename(dirname(profiles.codexProfileHomes(cfg, candidate.id).work.home)) === key);
  if (!p) denied("unavailable");
  const loadSeat = async () => {
    const current = await load();
    if (current.localCodex?.enabled !== true || current.device?.id !== cfg.device.id ||
        current.localCodex.authorityDeviceId !== cfg.device.id || current.stateDir !== cfg.stateDir ||
        !current.localCodex.profiles.some((seat) => seat.id === p.id && seat.email === p.email))
      denied("unavailable");
    if (!policy.accountAllowedHere(current, "codex", p.id)) denied("other_machine");
    return current;
  };
  const revision = () => {
    const st = statSync(configPath, { bigint: true });
    return [st.dev, st.ino, st.ctimeNs, st.size].join("/");
  };
  const unchanged = (version) => {
    if (manager.configPath() !== configPath || revision() !== version) denied("unavailable");
  };
  async function inspectForUsage(request) {
    try {
      return await profiles.inspectCodexProfileQualification(request);
    } catch (error) {
      if (
        error?.reason !== "profile_provider_unqualified" ||
        typeof profiles.restoreCodexProfileConfig !== "function"
      ) throw error;
    }
    const version = revision();
    const config = await loadSeat();
    unchanged(version);
    if (observer?.signal.aborted) denied("unavailable");
    // The manager backs up the settings and repairs only an idle, unfenced work profile.
    // The ordinary qualification and quota checks still decide whether to publish a meter.
    // spec[ref harness.credentials.untouched]
    await profiles.restoreCodexProfileConfig({ config, id: p.id });
    unchanged(version);
    if (observer?.signal.aborted) denied("unavailable");
    pool = await getPool(config);
    return profiles.inspectCodexProfileQualification({ config, id: p.id });
  }
  const row = await inspect(
    p,
    op === "observe" || op === "launch" ? inspectForUsage : undefined,
  );
  // Route selection can outlive this bridge invocation. Match the qualified
  // account and launcher from discovery without exporting private profile paths.
  const routeBinding = (profile) => createHash("sha256")
    .update(JSON.stringify([configPath, cfg.device.id, p.id, p.email, ...bindingFields.map((field) => profile[field])]))
    .digest("hex");
  // Native initialization completes before the manager can record its client.
  // Bound those first RPCs, then let the manager collect each client on cancellation.
  const native = observer ? await module("resets") : null;
  if (observer && typeof native.createCodexClient !== "function") denied("unavailable");
  const createClient = async (options) => {
    const transport = new AbortController();
    const client = await native.createCodexClient({
      ...options, timeoutMs: op === "observe" ? 3_000 : 15_000, signal: transport.signal,
    });
    let collected;
    const close = () => collected ??= client.close();
    const stopClient = () => {
      transport.abort();
      close().catch(noop);
    };
    if (observer.signal.aborted) stopClient();
    else observer.signal.addEventListener("abort", stopClient, { once: true });
    return Object.assign(Object.create(client), { close });
  };
  if (op === "qualify") {
    if (row.reason === "qualification_expired") {
      const current = await loadSeat();
      if (observer.signal.aborted) denied("unavailable");
      const proof = await profiles.qualifyCodexProfile({
        config: current,
        id: p.id,
        createClient,
      });
      if (observer.signal.aborted || proof?.state !== "collected")
        return report({
          ...row,
          reason: proof?.reason === "profile_busy" ? "busy" : "unavailable",
        });
      pool = await getPool();
      return report(await inspect(p));
    }
    return report(row);
  }
  if (op === "models") {
    if (!row.ready || !sha(row.identity)) denied(row.reason);
    const { readCodexProfileLimits } = await module("resets");
    if (typeof readCodexProfileLimits !== "function") denied("unavailable");
    const version = revision();
    const current = await loadSeat();
    const bound = await profiles.resolveCodexProfile({ config: current, id: p.id });
    if (bound.profileKey !== key || bound.accountKey !== row.identity ||
        (await sessions.managedSessions(bound)).open.length) denied("unavailable");
    const until = Date.now() + 8000;
    let catalog, reader, stamp, inspected;
    const result = await profiles.inspectCodexProfile({
      config: current,
      id: p.id,
      createClient: options => catalogClient(options, bound, until, async client => {
        if (reader) denied("unavailable");
        reader = client;
        // The manager can move an idle folder to a newer verified build under
        // its lock. Bind the catalog to the build it actually started, then
        // require the same qualified binding again after collection.
        inspected = { ...bound, executable: options.executable, version: client.clientVersion };
        const before = await client.request("account/read", { refreshToken: false });
        if (before.account.email?.trim().toLowerCase() !== p.email.trim().toLowerCase()) denied("unavailable");
        const identify = () => readCodexProfileLimits(client, before.account, () => Date.now() / 1000);
        stamp = client.authRevision;
        let proof = await identify();
        // A delayed startup notification can cross the first reading. Discard
        // it only if the observed account matched, then require a stable read.
        if (stamp === 0 && client.authRevision === 1 && proof.observedKey === row.identity) {
          stamp = client.authRevision;
          proof = await identify();
        }
        if (stamp !== client.authRevision || proof.observedKey !== row.identity ||
            proof.status?.accountKey !== row.identity) denied("unavailable");
        catalog = await readModels(client, until);
      }),
    });
    if (!catalog || !reader.finished || reader.authRevision !== stamp || result?.state !== "collected" ||
        result.custodyCollected !== true || result.identity?.id !== p.id ||
        result.identity.emailMatchesExpected !== true || result.identity.accountKey !== row.identity ||
        result.status?.accountKey !== row.identity || capacity.summarizeCodexWindows(result.status, Date.now()).quotaLimited)
      denied("unavailable");
    const latest = await profiles.resolveCodexProfile({ config: await loadSeat(), id: p.id });
    if (!sameBinding(inspected, latest)) denied("unavailable");
    const ledger = await files.readJSON(join(latest.lockDir, "runtime-state.json"), { optional: true });
    const now = Date.now();
    if (ledger?.uncertain || ledger?.retryAfter > now) denied("unavailable");
    const models = catalog.filter(row => !capacity.modelHold(ledger, row.model, now));
    unchanged(version);
    return report({ identity: routeBinding(latest), models });
  }
  if (op === "observe") {
    const none = { reason: row.reason, usage: null, payer_key: null, plan: null };
    // A failed meter read cannot revoke a known restriction.
    const unavailable = () => report(row.ready ? { ...none, reason: "unavailable" } : none);
    const canObserve = row.ready || ["needs_reconciliation", "busy", "quota_limited", "reserve_held"].includes(row.reason);
    if (!canObserve) return report(none);
    if (typeof profiles.withQualifiedUsage !== "function" || !sha(row.identity))
      return unavailable();
    const current = await loadSeat();
    const profile = await profiles.resolveCodexProfile({ config: current, id: p.id, requireQualified: false });
    if (observer.signal.aborted || profile.profileKey !== key) return unavailable();
    const readUsage = (_unused, identity, status) => {
      if (observer.signal.aborted || identity?.id !== p.id || !identity.emailMatchesExpected ||
          identity.accountKey !== row.identity || status?.accountKey !== row.identity)
        denied("unavailable");
      const windows = status?.windows || [],
        now = Math.floor(Date.now() / 1000);
      const bucket = (kind, defaultSecs) => {
        const w = windows.find((w) => w.kind === kind);
        return w &&
          Number.isFinite(w.usedPercent) &&
          w.usedPercent >= 0 &&
          w.usedPercent <= 100
          ? {
              used: Math.round(w.usedPercent * 100),
              window_secs:
                w.windowDurationMins > 0
                  ? w.windowDurationMins * 60
                  : defaultSecs,
              resets_at_secs: w.resetsAt ?? null,
            }
          : null;
      };
      let five_hour = bucket("primary", 18000);
      let weekly = bucket("secondary", 604800);
      if (!weekly && five_hour?.window_secs === 604800) {
        weekly = five_hour;
        five_hour = null;
      }
      const quota = capacity.summarizeCodexWindows(status, Date.now());
      const reason = quota.quotaLimited ? "quota_limited" : row.reason === "reserve_held" ? "reserve_held" : "ready";
      return {
        quota,
        reason,
        usage:
          five_hour || weekly
            ? {
                observed_at_secs: now,
                five_hour,
                weekly,
                groups: [],
                earned_reset_available: false,
              }
            : null,
      };
    };
    let result = await profiles.withQualifiedUsage(
      { config: current, id: p.id, createClient, includeTrailPayer: true },
      readUsage,
    );
    // An idle-only meter read can decline a profile that accepts concurrent
    // launches. The manager's inspection has its own lock, journal, and identity
    // checks. Never turn a lock conflict or an unresolved child into availability.
    if (row.ready && result?.state === "blocked" && result.reason === "profile_busy" &&
        result.noClientLaunched === true && !observer.signal.aborted &&
        typeof profiles.inspectCodexProfile === "function") {
      const active = await sessions.managedSessions(profile);
      if (!active.open.length && active.live.length) {
        const config = await loadSeat();
        const bound = await profiles.resolveCodexProfile({ config, id: p.id });
        if (!sameBinding({ ...profile, accountKey: row.identity }, bound)) return unavailable();
        const check = await profiles.inspectCodexProfile({ config, id: p.id, createClient });
        if (check?.state === "collected" && check.custodyCollected === true) {
          const reading = readUsage(undefined, check.identity, check.status);
          if (!reading.usage) return unavailable();
          result = { state: "collected", custodyCollected: true, identity: check.identity, result: reading };
        }
      }
    }
    if (observer.signal.aborted || result?.state !== "collected" || result.custodyCollected !== true || result.identity?.accountKey !== row.identity || !result.result)
      return unavailable();
    const { quota, ...observation } = result.result;
    await sessions.managedProfileLock(profile, async () => {
      if (observer.signal.aborted) denied("unavailable");
      const version = revision();
      const currentPolicy = await loadSeat();
      const latest = await profiles.resolveCodexProfile({ config: currentPolicy, id: p.id });
      // An unresolved snapshot has no qualification key before the passive reader recovers it.
      if (!sameBinding({ ...profile, accountKey: row.identity }, latest) || latest.profileKey !== key || latest.accountKey !== row.identity)
        denied("unavailable");
      const file = join(profile.lockDir, "runtime-state.json");
      const ledger = (await files.readJSON(file, { optional: true })) ?? {
        version: 1,
      };
      if (currentPolicy.reserveLastAccount === true) {
        const family = await capacity.localCodexCapacity(currentPolicy, Date.now(), {
          refresh: false,
          reserveOnly: true,
          inspect: request => request.id === p.id
            ? { ...latest, qualified: true, blocked: false, busy: false }
            : profiles.inspectCodexProfileQualification(request),
        });
        if (!quota.quotaLimited && family?.holdBack !== false) observation.reason = "reserve_held";
      }
      if (observer.signal.aborted || ledger.version !== 1 || ledger.uncertain) denied("unavailable");
      unchanged(version);
      if (!capacity.applyCodexQuota(ledger, quota, Date.now())) denied("unavailable");
      await files.writePrivate(file, ledger);
      unchanged(version);
    }, { deadlineAt: Date.now() + 2_000, signal: observer.signal });
    if (observer.signal.aborted) return unavailable();
    // Only the manager's final, collected result can attest this key. Its
    // internal profile/qualification key is a different hash.
    const payer = result.trailPayer;
    observation.payer_key = sha(payer?.accountKey) ? payer.accountKey : null;
    observation.plan = observation.payer_key && typeof payer.plan === "string" &&
      /^[a-zA-Z0-9 ._()-]{1,79}$/.test(payer.plan) ? payer.plan : null;
    return report(observation);
  }
  if (op !== "launch" || !row.ready)
    denied(row.reason === "ready" ? "unavailable" : row.reason);
  const routedIdentity = process.env.VAPOR_MANAGED_CODEX_MODEL_BINDING;
  const bound = await profiles.resolveCodexProfile({ config: await loadSeat(), id: p.id });
  if (routedIdentity && (!sha(routedIdentity) || routedIdentity !== routeBinding(bound))) denied("unavailable");
  const opts = clientArgs(args);
  let child,
    completed,
    record,
    runningProfile,
    sent = false,
    canceled = false;
  const stop = (sig) => {
    canceled = true;
    if (child?.pid) {
      try {
        process.kill(-child.pid, sig);
      } catch {}
    }
  };
  const stopTerm = () => stop("SIGTERM");
  const stopHup = () => stop("SIGHUP");
  process.on("SIGTERM", stopTerm);
  process.on("SIGHUP", stopHup);
  try {
    await sessions.managedProfileLock(
      bound,
      async () => {
        const latest = await loadSeat();
        const profile = await profiles.resolveCodexProfile({
          config: latest,
          id: p.id,
          settle: true,
        });
        if (!sameBinding(profile, bound) || profile.profileKey !== key || profile.accountKey !== row.identity)
          denied("unavailable");
        const current = await sessions.managedSessions(profile);
        if (current.open.length) denied("needs_reconciliation");
        const ledger = await files.readJSON(
          join(profile.lockDir, "runtime-state.json"),
          { optional: true },
        );
        if (
          ledger?.uncertain ||
          ledger?.retryAfter > Date.now() ||
          (opts.model && capacity.modelHold(ledger, opts.model, Date.now()))
        )
          denied("quota_limited");
        const verified = await profiles.verifyCodexProfileAuth({
          config: latest,
          profile,
        });
        if (
          verified.identityVerified !== true ||
          verified.accountKey !== row.identity
        )
          denied("unavailable");
        if (
          capacity.summarizeCodexWindows(verified.status, Date.now())
            .quotaLimited
        )
          denied("quota_limited");
        if (canceled) denied("unavailable");
        runningProfile = profile;
        const sessionId = randomUUID(),
          operationId = randomUUID();
        record = await sessions.openManagedSession(profile, {
          sessionId,
          operationId,
          attemptId: sessionId,
          fence: 1,
        });
        const env = profiles.directCodexEnvironment(profile, process.env);
        child = spawn(
          vapor,
          ["__diocles-codex-foreground", profile.executable, ...opts.argv],
          { stdio: ["inherit", "inherit", "inherit", "pipe"], env },
        );
        completed = new Promise((done, fail) => {
          child.once("error", fail);
          child.once("exit", (code, signal) =>
            done(code ?? (signal ? 128 : 1)),
          );
        });
        completed.catch(noop);
        await new Promise((ok, no) => {
          child.once("spawn", ok);
          child.once("error", no);
        });
        record = await sessions.markManagedSession(profile, record, {
          pid: child.pid,
          pgid: child.pid,
        });
        // The foreground helper is still waiting on fd 3. Rebind after the last
        // durable custody write, then authorize only that specific child.
        const version = revision();
        const currentPolicy = await loadSeat();
        const finalProfile = await profiles.resolveCodexProfile({ config: currentPolicy, id: p.id });
        if (!sameBinding(finalProfile, profile))
          denied("unavailable");
        if (currentPolicy.reserveLastAccount === true) {
          const family = await capacity.localCodexCapacity(currentPolicy, Date.now(), {
            refresh: false,
            reserveOnly: true,
            // The selected work folder was qualified and authenticated under our
            // lock above. Counting that lock as another busy member would hold
            // the reserve a seat early. Diocles still checks every native ledger.
            inspect: (request) => request.id === p.id
              ? { ...profile, qualified: true, blocked: false, busy: false }
              : profiles.inspectCodexProfileQualification(request),
          });
          if (!family || family.holdBack !== false) denied("reserve_held");
        }
        unchanged(version);
        if (canceled) denied("unavailable");
        child.stdio[3].on("error", noop);
        child.stdio[3].end("G");
        sent = true;
      },
      { deadlineAt: Date.now() + 5000 },
    );
    process.exitCode = await completed;
  } finally {
    if (child && !sent) {
      child.stdio[3]?.destroy();
      await completed?.catch(noop);
    }
    if (record) {
      let gone = true;
      if (child?.pid) {
        try {
          process.kill(-child.pid, 0);
          gone = false;
        } catch (e) {
          gone = e.code === "ESRCH";
        }
      }
      await sessions.managedProfileLock(runningProfile, async () => {
        if (gone) await sessions.closeManagedSession(runningProfile, record);
        else
          await sessions.markManagedSession(runningProfile, record, {
            state: "fenced",
          });
      });
    }
    process.off("SIGTERM", stopTerm);
    process.off("SIGHUP", stopHup);
  }
}
// The profile manager registers the child before its first request, checks the
// account and quota, and collects the child before returning an inspection.
// Its reset client has no model/list method. This client can only read.
async function catalogClient(options, bound, until, collect) {
  const { executable, cwd, env, onStarted, profileContext } = options;
  if (profileContext !== true || typeof onStarted !== "function" ||
      cwd !== bound.cwd || env.CODEX_HOME !== bound.home ||
      env.CODEX_SQLITE_HOME !== bound.sqliteHome) denied("unavailable");
  const child = spawn(executable, [...clientArgs([]).argv, "app-server", "--listen", "stdio://"],
    { cwd, env, detached: true, stdio: ["pipe", "pipe", "ignore"] });
  const custody = { pid: child.pid, pgid: child.pid };
  let stopped = false, sequence = 0, revision = 0, failed = false, finished = false;
  const exited = new Promise(resolve => {
    const done = () => { stopped = true; resolve(); };
    child.once("error", done);
    child.once("exit", done);
  });
  const stop = () => {
    failed = true;
    child.stdin.destroy();
    child.stdout.destroy();
    if (!stopped) child.kill("SIGKILL");
  };
  child.stdin.on("error", stop);
  const timer = setTimeout(stop, Math.max(1, until - Date.now()));
  const close = async () => {
    child.stdin.end();
    const giveUp = setTimeout(stop, 1500);
    // A final account notification can follow the last reply in the same
    // buffer. Drain to EOF before accepting a stable identity.
    try {
      for await (const msg of messages) {
        if (!notification(msg)) denied("unavailable");
      }
    } catch {
      stop();
    }
    await exited;
    clearTimeout(giveUp);
    clearTimeout(timer);
    let groupGone = false;
    // The last app-server helper can outlive its leader briefly. Only ESRCH
    // proves the manager may close the operation.
    const deadline = Date.now() + 1000;
    while (custody.pgid > 1) {
      try { process.kill(-custody.pgid, 0); }
      catch (error) { groupGone = error.code === "ESRCH"; break; }
      if (Date.now() >= deadline) break;
      await delay(25);
    }
    finished = !failed && stopped && groupGone;
    return { stopped, groupGone };
  };
  // Reject oversized lines before parsing. No prompt, approval, or token
  // exchange belongs to this protocol.
  async function* replies() {
    let tail = Buffer.alloc(0), budget = 16 * 1024 * 1024;
    for await (const chunk of child.stdout) {
      budget -= chunk.length;
      if (budget < 0) denied("unavailable");
      const bytes = Buffer.concat([tail, chunk]);
      let start = 0;
      for (;;) {
        const end = bytes.indexOf(10, start);
        if ((end < 0 ? bytes.length : end) - start > 4 * 1024 * 1024) denied("unavailable");
        if (end < 0) break;
        yield JSON.parse(bytes.toString("utf8", start, end));
        start = end + 1;
      }
      tail = bytes.subarray(start);
    }
    if (tail.length) denied("unavailable");
  }
  const messages = replies();
  let account;
  function notification(msg) {
    if (typeof msg?.method !== "string" || msg.id !== undefined) return false;
    if (msg.method === "account/updated") revision++;
    return true;
  }
  const write = value => child.stdin.write(JSON.stringify(value) + "\n");
  const request = async (method, params) => {
    if (!["initialize", "account/read", "account/rateLimits/read", "model/list"].includes(method) ||
        (method === "account/read" && params?.refreshToken !== false) || failed || Date.now() >= until)
      denied("unavailable");
    const id = ++sequence;
    write({ id, method, params });
    for (;;) {
      const { value: msg } = await messages.next();
      if (!msg || typeof msg !== "object" || failed || Date.now() >= until) denied("unavailable");
      if (notification(msg)) continue;
      if (msg.id !== id || msg.method !== undefined || msg.error || !msg.result) denied("unavailable");
      // The manager reads the identity again after the catalog. An email can
      // belong to several workspaces, so compare every field across both reads.
      if (method === "account/read") {
        if (msg.result.requiresOpenaiAuth !== true || msg.result.account?.type !== "chatgpt" ||
            (account && !isDeepStrictEqual(msg.result.account, account))) denied("unavailable");
        account = msg.result.account;
      }
      return msg.result;
    }
  };
  const client = { request, close, custody,
    get authRevision() { return revision; },
    get finished() { return finished; },
  };
  try {
    if (!(child.pid > 1)) denied("unavailable");
    await onStarted(custody);
    const hello = await request("initialize", { clientInfo: { name: "vapor", title: "Vapor", version: "1.0.0" } });
    client.clientVersion = /^(?:vapor|codex(?:_cli_rs)?)\/(\d+\.\d+\.\d+)(?:\s|$)/.exec(hello.userAgent)?.[1];
    client.codexHome = hello.codexHome;
    if (!client.clientVersion || client.codexHome !== bound.home)
      denied("unavailable");
    write({ method: "initialized", params: {} });
    await collect(client);
  } catch {
    // Return even a failed reader so the manager can collect the registered
    // process and finish its journal. It cannot pass the identity check.
    stop();
  }
  return client;
}

async function readModels(client, until) {
  const models = [];
  const seen = new Set();
  let cursor = null;
  for (let i = 0; i < 8; i++) {
    if (Date.now() >= until) denied("unavailable");
    const page = await client.request("model/list", { cursor, limit: 100, includeHidden: false });
    if (!Array.isArray(page?.data) || page.data.length > 100) denied("unavailable");
    for (const model of page.data) {
      if (model?.hidden !== undefined && model.hidden !== false) continue;
      const id = model?.model === undefined ? model?.id : model.model;
      if (typeof id !== "string" || id.length > 160 || !Array.isArray(model?.supportedReasoningEfforts)) continue;
      models.push({ model: id, supportedReasoningEfforts: model.supportedReasoningEfforts.slice(0, 16).map(e => ({
        reasoningEffort: typeof e?.reasoningEffort === "string" ? e.reasoningEffort.slice(0, 16) : null,
      })) });
    }
    if (page.nextCursor == null) return models;
    if (typeof page.nextCursor !== "string" || !page.nextCursor || Buffer.byteLength(page.nextCursor) > 256 || seen.has(page.nextCursor)) denied("unavailable");
    seen.add(page.nextCursor);
    cursor = page.nextCursor;
  }
  denied("unavailable");
}

function clientArgs(input) {
  const argv = [],
    switches = [
      "--no-alt-screen",
      "--full-auto",
      "--dangerously-bypass-approvals-and-sandbox",
      "--search",
    ];
  let model = null;
  let reviewer = false, workspace = false, onRequest = false, conflictingPolicy = false;
  for (let i = 0; i < input.length; i++) {
    const raw = input[i];
    // Split only named options that already take a value. The first "="
    // separates the name. Config entries keep their own key and value.
    const equals = raw.startsWith("--") ? raw.indexOf("=") : -1;
    const flag = equals > 0 ? raw.slice(0, equals) : raw;
    if (raw === "--") {
      argv.push(...input.slice(i));
      break;
    }
    if (raw === "--approve-for-me" || raw === "--not-so-yolo") {
      // Some managed clients predate this spelling. Pass the same bounded
      // policy as Vapor's automatic mode, never a bypass flag.
      if (reviewer || workspace || onRequest || conflictingPolicy) denied("unavailable");
      reviewer = workspace = onRequest = true;
      argv.push("--sandbox", "workspace-write", "--ask-for-approval", "on-request",
        "-c", 'approvals_reviewer="auto_review"');
      continue;
    }
    if (switches.includes(raw)) {
      if (flag !== "--no-alt-screen" && flag !== "--search") conflictingPolicy = true;
      argv.push(flag);
      continue;
    }
    if (
      [
        "--model",
        "-m",
        "--sandbox",
        "-s",
        "--ask-for-approval",
        "-a",
        "-c",
        "--config",
      ].includes(flag)
    ) {
      const value = equals > 0 ? raw.slice(equals + 1) : input[++i];
      if (typeof value !== "string" || !value || value.startsWith("-"))
        denied("unavailable");
      if (flag === "-c" || flag === "--config") {
        if (value === 'approvals_reviewer="auto_review"' || value === "approvals_reviewer=auto_review") {
          if (reviewer) denied("unavailable");
          reviewer = true;
        } else if (!/^(model_reasoning_effort|model_verbosity)=[a-zA-Z0-9"_-]+$/.test(value))
          denied("unavailable");
      }
      if (flag === "--sandbox" || flag === "-s") {
        if (!workspace && value === "workspace-write") workspace = true;
        else conflictingPolicy = true;
      }
      if (flag === "--ask-for-approval" || flag === "-a") {
        if (!onRequest && value === "on-request") onRequest = true;
        else conflictingPolicy = true;
      }
      if (flag === "--model" || flag === "-m") {
        // Admission and the client must agree on a single model.
        if (model !== null) denied("unavailable");
        model = value;
      }
      argv.push(flag, value);
      continue;
    }
    denied("unavailable");
  }
  // Only an explicitly bounded launch can select the automatic reviewer.
  if (reviewer && (!workspace || !onRequest || conflictingPolicy)) denied("unavailable");
  return {
    model,
    argv: [
      "-c",
      'model_provider="openai"',
      "-c",
      'forced_login_method="chatgpt"',
      "-c",
      'chatgpt_base_url="https://chatgpt.com/backend-api/"',
      "-c",
      'cli_auth_credentials_store="file"',
      ...argv,
    ],
  };
}
try {
  await run();
} catch (e) {
  if (op === "launch")
    process.stderr.write(
      `Managed Codex launch declined (${reasons.has(e?.reason) ? e.reason : "unavailable"}).\n`,
    );
  process.exitCode = 1;
} finally {
  if (observer) {
    clearTimeout(readBudget);
    process.off("SIGTERM", cancel);
    process.off("SIGHUP", cancel);
    if (watchParent) process.stdin.destroy();
  }
}
