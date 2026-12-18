// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// The endpoint is used for address validation only. Every call below goes to
// the fixture's own CLI through its local Unix socket. No browser UI is opened.
import Foundation
import VaporBrowserCore

enum Problem: Error { case denied, oversized, badShape }
let env = ProcessInfo.processInfo.environment
let home = URL(fileURLWithPath: env["HOME"]!, isDirectory: true)
let subject = try String(contentsOf: home.appendingPathComponent("subject"), encoding: .utf8)
precondition(env["VAPOR_DAEMON_URL"] == "unix://" + home.path + "/host.sock")
precondition(!subject.isEmpty && env["VAPOR_SESSION_ID"]?.isEmpty == false)
let address = URL(string: "http://127.0.0.1:7846/rpc")!
let endpoint = home.appendingPathComponent("bin/vapor")
func request(_ argv: [String], _ data: Data?) throws -> Data {
  let read = argv == ["panel", "read"] || argv == ["panel", "context"]
  guard (read && data == nil) || (argv == ["panel", "set", "--json-stdin"] && data != nil) else {
    throw Problem.badShape
  }
  let cli = Process()
  let input = Pipe()
  let output = Pipe()
  cli.executableURL = endpoint
  cli.arguments = argv
  cli.standardInput = input
  cli.standardOutput = output
  cli.standardError = FileHandle.nullDevice
  try cli.run()
  let limit = DispatchWorkItem { if cli.isRunning { cli.terminate() } }
  DispatchQueue.global().asyncAfter(deadline: .now() + 5, execute: limit)
  defer {
    limit.cancel()
    if cli.isRunning { cli.terminate() }
  }
  if let data { try input.fileHandleForWriting.write(contentsOf: data) }
  try input.fileHandleForWriting.close()
  var reply = Data()
  while let chunk = try output.fileHandleForReading.read(upToCount: 32768), !chunk.isEmpty {
    guard reply.count + chunk.count < 65536 else { throw Problem.oversized }
    reply.append(chunk)
  }
  cli.waitUntilExit()
  guard cli.terminationStatus == 0 else { throw Problem.denied }
  return reply
}
func current() throws -> [String: Any] {
  let panel =
    try JSONSerialization.jsonObject(with: request(["panel", "read"], nil)) as! [String: Any]
  guard panel["kind"] as? String == "session", panel["id"] as? String == subject,
    panel["host_id"] as? String == "fixture-host"
  else { throw Problem.badShape }
  return panel
}
func commit(_ panel: [String: Any]) throws {
  _ = try request(["panel", "set", "--json-stdin"], JSONSerialization.data(withJSONObject: panel))
}
var edits = 0
// Insert a Links tab after the client's first read. Only a fresh read and
// retry can retain that edit and attach the correct Browser tab.
let call: SessionPanel.Call = { args, body in
  if args == ["panel", "set", "--json-stdin"] {
    edits += 1
    if edits == 1 {
      var panel = try current()
      var tabs = panel["tabs"] as! [[String: Any]]
      precondition(tabs.count == 1 && tabs[0]["app"] as? String == "forum")
      tabs.append(["title": "Sources", "id": "reader", "app": "links", "pinned": true])
      panel["tabs"] = tabs
      try commit(panel)
    }
  }
  let answer = try request(args, body.map { try JSONEncoder().encode($0) })
  return try JSONDecoder().decode(JSONValue.self, from: answer)
}
var origin = env
origin["VAPOR_TASK_ID"] = subject
let panel = SessionPanel(endpoint: address, environment: origin, call: call)!
precondition(!panel.pinBrowser(tabId: "https://example.org/"))
let opening = Data(
  #"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"browser_open"}}"#.utf8)
let reply =
  #"{"jsonrpc":"2.0","id":4,"result":{"structuredContent":{"panelTabId":"tab_17"},"isError":false}}"#
for invalid in [
  reply.replacingOccurrences(of: "4", with: "5"),
  reply.replacingOccurrences(of: "false", with: "true"),
] {
  precondition(SessionPanel.openedTab(request: opening, reply: Data(invalid.utf8)) == nil)
}
guard let id = SessionPanel.openedTab(request: opening, reply: Data(reply.utf8)) else {
  throw Problem.badShape
}
precondition(panel.pinBrowser(tabId: id))
precondition(edits == 2)
precondition(panel.pinBrowser(tabId: "tab_17") && edits == 2)
var saved = try current()
var tabs = saved["tabs"] as! [[String: Any]]
precondition(tabs.map { $0["id"] as! String } == ["forum", "reader", "browser-tab_17"])
precondition(
  tabs[2]["target"] as! String == "tab_17" && saved["focus"] as! String == "browser-tab_17")
let response: [String: Any] = [
  "revision": saved["revision"]!, "tabs": tabs, "focus": saved["focus"]!,
]
try JSONSerialization.data(withJSONObject: response, options: [.sortedKeys]).write(
  to: home.appendingPathComponent("response.json"))
tabs[2]["pinned"] = false
tabs[2]["title"] = "Manual"
saved["tabs"] = tabs
try commit(saved)
precondition(!panel.pinBrowser(tabId: "tab_17") && edits == 2)
var other = origin
other["VAPOR_TASK_ID"] = "other"
let unrelated = SessionPanel(endpoint: address, environment: other, call: call)!
precondition(!unrelated.pinBrowser(tabId: "tab_18") && edits == 2)
let verified = try current()
let kept = verified["tabs"] as! [[String: Any]]
precondition(
  kept.count == 3 && kept[2]["pinned"] as! Bool == false && kept[2]["title"] as! String == "Manual")
