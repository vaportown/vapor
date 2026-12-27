#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
# An offline, single-turn subscription server. No real account, tools or API.
set -eu
mode=
if test -f "$CODEX_HOME/mode"; then IFS= read -r mode < "$CODEX_HOME/mode" || :; fi
case "$*" in
    *cli_auth_credentials_store*) exit 81 ;;
    *'model_provider="openai"'*'forced_login_method="chatgpt"'*'chatgpt_base_url="https://chatgpt.com/backend-api/"'*'--disable shell_tool'*'--disable hooks'*'app-server --listen stdio://') ;;
    *) exit 82 ;;
esac
test . -ef "$TMPDIR"
test "$TMPDIR" != "$CODEX_HOME"
test "${HOME-}" != "$CODEX_HOME"
test "$DO_NOT_TRACK" = 1
test -z "${VAPOR_TEST_CODEX_SUMMARY+x}"
if test -d "$CODEX_HOME/env"; then /usr/bin/env > "$CODEX_HOME/env/${mode:-file}"; fi
if test "$mode" = keyring; then
    test "$HOME" = "${CODEX_HOME%/*}/home"
    test "$CFFIXED_USER_HOME" = "${CODEX_HOME%/*}/fixed"
elif test -f "$CODEX_HOME/auth.json"; then
    test "$HOME" = "$TMPDIR"
    test "$CFFIXED_USER_HOME" = "$TMPDIR"
fi
receive() {
    IFS= read -r packet || exit 0
    case "$packet" in *'"method":"'"$1"'"'*) ;; *) exit 83 ;; esac
}
send() { printf '%s\n' "$1"; }
# Codex sends this once, as soon as it knows the server of the login's workspace. The tests
# that expect an answer get it at three different moments.
workspace_known() {
    case "$mode" in empty-balance) moment=thread ;; keyring) moment=turn ;; *) moment=start ;; esac
    test "$1" != "$moment" || send '{"method":"account/updated","params":{"authMode":"chatgpt","planType":"pro","reason":"workspaceRoutingReady"}}'
}
receive initialize
send '{"id":1,"result":{}}'
send '{"method":"configWarning","params":{"summary":"Codex could not find bubblewrap on PATH.","details":null}}'
send '{"method":"remoteControl/status/changed","params":{"status":"disabled"}}'
receive initialized
receive config/read
store=file
if test "$mode" = keyring; then store=keyring; fi
redirect=null
if test "$mode" = redirect; then redirect='"https://example.invalid"'; fi
send '{"id":2,"result":{"config":{"model_provider":"openai","forced_login_method":"chatgpt","chatgpt_base_url":"https://chatgpt.com/backend-api/","cli_auth_credentials_store":"'"$store"'","model_providers":{},"openai_base_url":'"$redirect"',"history":{"persistence":"none"},"web_search":"disabled","notify":[],"mcp_servers":{},"analytics":{"enabled":false},"feedback":{"enabled":false},"otel":{"log_user_prompt":false,"exporter":"none","trace_exporter":"none","metrics_exporter":"none"},"features":{"sleep_tool":false,"apps":false,"browser_use":false,"computer_use":false,"goals":false,"hooks":false,"image_generation":false,"memories":false,"multi_agent":false,"plugins":false,"shell_tool":false,"unbounded_connection_retries":false,"unified_exec":false,"view_image":false}}}}'
workspace_known start
receive thread/start
case "$packet" in
    *'"allowProviderModelFallback":false'*'"dynamicTools":[]'*'"environments":[]'*'"isolatedDynamicTools":true'*'"model":"gpt-6.1-terra"'*'"runtimeWorkspaceRoots":[]'*) ;;
    *) exit 84 ;;
esac
isolation=true
model=gpt-6.1-terra
plan=pro
kind=chatgpt
window='{"usedPercent":5,"windowDurationMins":10080,"resetsAt":@RESET@}'
case "$mode" in
    warning) send '{"method":"warning","params":{}}' ;;
    new-login) send '{"method":"account/updated","params":{"authMode":"chatgpt","planType":"pro","reason":null}}' ;;
    new-reason) send '{"method":"account/updated","params":{"authMode":"chatgpt","planType":"pro","reason":"other"}}' ;;
    no-isolation) isolation=false ;;
    wrong-model) model=gpt-6.1-astra ;;
    tools) send '{"id":71,"method":"item/tool/call","params":{}}' ;;
    managed) plan=enterprise ;;
    empty-balance) plan=prolite ;;
    signed-out) kind=apiKey ;;
    exhausted) window='{"usedPercent":100,"windowDurationMins":10080,"resetsAt":@RESET@}' ;;
    incomplete) window='{"usedPercent":5}' ;;
esac
thread='{"id":"thread","ephemeral":true,"modelProvider":"openai","path":null}'
send '{"id":3,"result":{"cwd":"'"$(pwd -P)"'","thread":'"$thread"',"isolatedDynamicTools":'"$isolation"',"model":"'"$model"'","modelProvider":"openai","reasoningEffort":"low","serviceTier":null,"approvalPolicy":"never","instructionSources":[],"runtimeWorkspaceRoots":[],"sandbox":{"type":"readOnly","networkAccess":false}}}'
workspace_known thread
send '{"method":"thread/started","params":{"thread":'"$thread"'}}'
receive account/read
identity='{"type":"'"$kind"'","accountId":"expected","planType":"'"$plan"'"}'
send '{"id":4,"result":{"account":'"$identity"'}}'
receive account/rateLimits/read
credits='{"hasCredits":false,"unlimited":false,"balance":null}'
if test "$mode" = empty-balance; then credits='{"hasCredits":false,"unlimited":false,"balance":"0.00"}'; fi
if test "$mode" = credits; then credits='{"hasCredits":true,"unlimited":false,"balance":"1.25"}'; fi
send '{"id":5,"result":{"rateLimits":{"allowed":true,"credits":'"$credits"',"primary":'"$window"',"secondary":null,"planType":"'"$plan"'"}}}'
receive account/read
if test "$mode" = credits-late; then
    send '{"method":"account/rateLimits/updated","params":{"rateLimits":{"credits":{"hasCredits":true,"unlimited":false,"balance":"1.00"}}}}'
fi
if test "$mode" = swapped; then identity='{"type":"chatgpt","accountId":"other","planType":"pro"}'; fi
if test "$mode" = withdraw; then printf 'revoked' > "$CODEX_HOME/permission"; fi
send '{"id":6,"result":{"account":'"$identity"'}}'
receive turn/start
printf '%s\n' "$packet" >> "$CODEX_HOME/dispatched"
start='{"id":"turn","status":"inProgress","error":null,"items":[]}'
accept() { send '{"id":7,"result":{"turn":'"$start"'}}'; }
thread_is() { send '{"method":"thread/status/changed","params":{"threadId":"thread","status":'"$1"'}}'; }
if test "$mode" = early-other-turn; then
    send '{"method":"turn/started","params":{"threadId":"thread","turn":{"id":"other","status":"inProgress","error":null,"items":[]}}}'
fi
# Codex usually replies first, but nothing makes it wait for that.
test "$mode" = keyring || accept
thread_is '{"type":"active","activeFlags":[]}'
send '{"method":"turn/started","params":{"threadId":"thread","turn":'"$start"'}}'
workspace_known turn
event() { send '{"method":"'"$1"'","params":{"threadId":"thread","turnId":"turn",'"$2"'}}'; }
event item/started '"item":{"type":"userMessage","id":"question"}'
event item/completed '"item":{"type":"userMessage","id":"question"}'
test "$mode" != keyring || accept
answer='{\"turn_summary\":\"The build passed.\",\"chapter_title\":\"Build status\",\"chapter_summary\":\"The test build passed.\",\"starts_chapter\":true,\"finalized_chapter\":null,\"outcome\":\"done\",\"asks\":[]}'
status=completed
case "$mode" in
    warning-after) send '{"method":"warning","params":{}}' ;;
    tool-after) event item/started '"item":{"type":"commandExecution","id":"tool"}' ;;
    different-turn) send '{"method":"item/started","params":{"turnId":"unrelated","threadId":"thread"}}' ;;
    failed) status=failed ;;
    malformed) answer='{}' ;;
esac
event item/started '"item":{"type":"agentMessage","id":"response"}'
item='{"type":"agentMessage","id":"response","text":"'"$answer"'"}'
event item/completed '"item":'"$item"
counts='{"inputTokens":24,"cachedInputTokens":3,"cacheWriteInputTokens":2,"outputTokens":8,"reasoningOutputTokens":5,"totalTokens":32}'
total="$counts"
if test "$mode" = mismatched-usage; then total='{}'; fi
meter='"tokenUsage":{"last":'"$counts"',"total":'"$total"'}'
event thread/tokenUsage/updated "$meter"
if test "$mode" = duplicate-usage; then event thread/tokenUsage/updated "$meter"; fi
send '{"method":"account/rateLimits/updated","params":{"rateLimits":{"planType":"'"$plan"'"}}}'
thread_is '{"type":"idle"}'
send '{"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","status":"'"$status"'","items":['"$item"'],"error":null}}}'
