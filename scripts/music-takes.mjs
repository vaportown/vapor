// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// spec[verify app.music.project]
// This script only runs inside the disposable wrapper created by
// test-music-takes.py. The regular CLI resolves its scoped Files access.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {readFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';

const home = process.env.HOME;
assert.equal(process.env.VAPOR_DAEMON_URL, 'unix://' + join(home, 'host.sock'));
assert.equal(process.cwd(), join(home, 'project'));
assert.ok(process.env.VAPOR_SESSION_ID);
const sdk = process.argv[2];
const cli = join(sdk, 'bin/vapor-music.mjs');
const {openProject, revise} = await import(pathToFileURL(join(sdk, 'studio/project.mjs')));
const {keep} = await import(pathToFileURL(join(sdk, 'bin/session-takes.mjs')));
const run = (command, args, input) => execFileSync(command, args, {
  timeout: 20000, maxBuffer: 8 << 20, killSignal: 'SIGKILL', input,
});
const host = (...args) => run(join(home, 'bin/vapor'), args);
const panel = () => JSON.parse(host('panel', 'read'));
const read = id => host('files', 'cat', id);
const music = (...args) => run(process.execPath, [cli, ...args]).toString().trim();
const save = project => JSON.parse(run(process.execPath, [cli, 'keep', '-'], JSON.stringify(project)));
const before = panel();
assert.equal(before.id, readFileSync(join(home, 'subject'), 'utf8'));
assert.equal(before.kind, 'session');
assert.equal(before.tabs[0].app, 'forum');
const original = {version: 1, score: 'v19.Spring/tempo=96/keys:epiano/A=chords:Am;keys:1-3-5-3-',
  credits: [{section: 0, part: 'keys', model: 'Private Composer', source: 'self-reported'}]};
const raw = JSON.stringify({...original, draft: 'Private notes', alternatives: ['Other take']});
const stored = [];
// Lose just the final tab update. The two imports must have already committed.
await assert.rejects(keep(raw, args => {
  if (args[0] === 'panel' && args[1] === 'set') throw Error('Lost tab write');
  const result = host(...args).toString().trim();
  if (args[0] === 'files') stored.push(result);
  return result;
}), error => stored.length === 2 && stored.every(id => error.message.includes(id)));
assert.deepEqual(panel(), before);
const first = save(original);
assert.deepEqual(stored, [first.project, first.wav]);
assert.equal(panel().tabs.length, before.tabs.length + 1);
const firstMix = read(first.wav);
music('project', first.project, '--out', 'first.vmusic');
const exported = openProject(readFileSync('first.vmusic', 'utf8'));
assert.deepEqual(exported, original);
const edit = revise(exported, {score: original.score.replace('1-3-5-3-', '1-5-3-5-')},
  {section: 0, part: 'keys'});
assert.deepEqual(edit.credits, []);
const second = save(edit);
assert.notEqual(first.project, second.project);
assert.notEqual(first.wav, second.wav);
assert.deepEqual(save(original), first);
assert.deepEqual(save(edit), second);
const selected = panel();
assert.equal(selected.tabs.length, before.tabs.length + 2);
assert.deepEqual(selected.tabs.slice(0, before.tabs.length), before.tabs);
assert.equal(selected.focus, selected.tabs.at(-1).id);

for (const [index, take, expected] of [[-2, first, original], [-1, second, edit]]) {
  const tab = selected.tabs.at(index);
  assert.equal(tab.app, 'music');
  assert.equal(tab.target, take.project + ':' + take.wav);
  assert.equal(tab.pinned, true);
  const project = read(take.project);
  assert.equal(tab.id, 'take-' + createHash('sha256').update(project).digest('hex'));
  assert.deepEqual(openProject(project.toString()), expected);
  const link = music('link', take.project);
  assert.equal(link, 'https://vapor.town/music/' + expected.score);
  assert.deepEqual(panel(), selected);
  const output = 'player' + index + '.wav';
  music('render', link, '--out', output, '--rate', '44100');
  assert.deepEqual(readFileSync(output), read(take.wav));
}
assert.deepEqual(read(first.wav), firstMix);
assert.deepEqual(openProject(readFileSync('first.vmusic', 'utf8')), original);

// A long link keeps the notes in a browser fragment.
const example = music('demo', 'gospel', 'a');
assert.ok(example.startsWith('https://vapor.town/music/play/#/v19.'));
const score = new URL(example).hash.slice(2);
writeFileSync('long.vmusic', JSON.stringify({version: 1, score, credits: []}), {flag:'wx', mode:0o600});
const long = host('files', 'add', 'long.vmusic').toString().trim();
assert.equal(music('link', long), example);
assert.deepEqual(panel(), selected);
