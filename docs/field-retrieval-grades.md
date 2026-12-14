# Grade a sample of Field retrievals

One Mission pass searched Field twice. Another searched once and found nothing. Choose a search at random and you’re twice as likely to hear about the first pass. To give each pass the same chance, sample passes first, then ask about one search in each selected pass.

The [offline evaluator](../scripts/eval-field-retrieval.py) plans invitations, selects a sample, and scores optional replies from a saved file. It makes no model calls and sends no invitations. Try the example from the repository root with Python 3 and `jq`.

For a project that opts in, the host can [collect feedback after a lookup](#collect-feedback-on-an-enrolled-host) during a Mission pass.

## Select two of three passes

Imagine three passes reviewing a guide. The first looked up a release and its correction. The second got an empty result. The third found a single passage. Build four synthetic receipts and save the invitations in a temporary directory.

```sh
sample_dir=$(mktemp -d)
python3 - > "$sample_dir/lookups.json" <<'PY'
import json

def lookup(number, visit, results, ms, cited, outcome):
    return {
        "id": f"{number:032x}", "pass_id": f"{visit:032x}",
        "result_count": results, "latency_ms": ms,
        "cited": cited, "task_outcome": outcome,
    }

print(json.dumps({
    "version": 2, "seed": "a" * 32, "sample_size": 2,
    "receipts": [
        lookup(1, 11, 2, 31, True, "corrected"),
        lookup(2, 11, 3, 56, None, None),
        lookup(3, 12, 0, 15, False, "failed"),
        lookup(4, 13, 1, 84, False, "accepted"),
    ],
    "feedback": [],
}))
PY

python3 scripts/eval-field-retrieval.py sample \
  < "$sample_dir/lookups.json" > "$sample_dir/invitations.json"
jq '{sampled_ids, pass_sampling_fraction, lookup_sampling_fractions}' \
  "$sample_dir/invitations.json"
```

With this seed the selected IDs end in `03` and `01`. Read the probability pairs as fractions.

| Lookup | Chance of selecting the pass | Chance within that pass | Overall chance |
| --- | ---: | ---: | ---: |
| `03`, the empty search | 2/3 | 1 | 2/3 |
| `01`, the first search in a pair | 2/3 | 1/2 | 2/6 |

An empty search can help an agent decide to withhold a claim. Dropping it from the input would hide a failure to retrieve evidence as well as a useful reason to abstain.

## Score one answer and one decline

Suppose the agent used the second passage from lookup `01`. It found the passage helpful, but the passage supported only part of its statement. The invitation for `03` was declined.

```sh
jq '.feedback = [{
  id: .receipts[0].id, usefulness: "helpful", rank: 2, evidence: "partial"
}] | .declined_ids = [.receipts[2].id]' \
  "$sample_dir/lookups.json" > "$sample_dir/graded.json"

digest=$(jq -er .cohort_digest "$sample_dir/invitations.json")
python3 scripts/eval-field-retrieval.py score --cohort "$digest" \
  < "$sample_dir/graded.json" > "$sample_dir/score.json"
jq '{eligible, eligible_passes, sampled, answered, declined,
     usable_pass_grades, helpful_count_bounds_in_sample, latency_ms}' \
  "$sample_dir/score.json"
```

Expect four eligible lookups, three eligible passes, two invitations, one answer, one decline, and one usable pass grade. The count of helpful results in the sample lies between **one and two**. You know the first answer. The decline could go either way. A single helpful answer cannot justify reporting that all searches helped.

The median latency is 31 ms and the 95th percentile is 84 ms. Both use nearest rank over **all four** lookups. An invitation decides who can grade a result. It has no effect on whose latency contributes to the report.

### Check for a changed sample

Change a single latency value in the stream. The scorer should reject the original digest with exit code 2, even though lookup `02` drew no invitation. Your saved files stay unchanged.

```sh
jq '.receipts[1].latency_ms += 1' "$sample_dir/graded.json" |
  python3 scripts/eval-field-retrieval.py score --cohort "$digest"
```

## Prepare your own cohort

Use a trusted export for one project, time window, and retrieval profile. Give every eligible logical search one row. Collapse retries, keep empty results, and use a new opaque ID for each original pass. Freeze the rows, sample size, and a fresh random 128-bit seed before you see any grades. Keep the original digest with the invitation list.

| Your question | Format | What `sample_size` counts |
| --- | --- | --- |
| How often did a lookup help? | Version 1. Omit `pass_id`. | Individual lookups, selected uniformly |
| What did a typical pass encounter? | Version 2. Include the same `pass_id` for all lookups in one pass. | Distinct passes, each contributing one uniformly selected lookup |

Keep the two analyses separate. In version 2, divide the pass sampling fraction by the number of eligible lookups in the pass to get each lookup’s inclusion probability. Even if you weight by the inverse probability, missing replies can bias the answer. Both commands return a null pass sampling fraction for an empty version 2 cohort. Only `sample` returns the individual probabilities.

Limit the file to 8 MiB and 10,000 receipts. Use 32 lowercase hexadecimal digits for the seed and every ID. The predictable values in this example are for reproduction. In a study use random IDs that reveal nothing about a query, source, path, endpoint, sign-in, transcript, or content hash.

### Ask for a grade

Ask the consuming agent once, after it uses the results or finishes the pass.

> Did the search help with this work? If you inspected a passage, which result did you open, and how much of the statement did it support? You can skip this question.

Use the [feedback schema](field-retrieval-feedback.schema.json) for answers. Put explicit declines in `declined_ids`. For a missing reply, leave the ID out of both lists. The scorer accepts each invited lookup at most once and rejects a rank beyond the result count.

| Field | What to record |
| --- | --- |
| `usefulness` | `helpful`, `irrelevant`, `misleading`, `missing` for absent evidence, or `unsure` |
| `rank` and `evidence` | A one-based result position and `supported`, `partial`, or `unsupported`. If the agent inspected nothing, use `null` and `unchecked`. This records the agent’s judgment. Verify sources independently. |
| `cited` | `true` if a trace shows a citation, `false` if the complete pass shows none, or `null` if the evidence is incomplete. A search counts once however many references it contributed. |
| `task_outcome` | `accepted`, `corrected`, or `failed` if someone independently witnessed the outcome by the freeze. Otherwise use `null`. Several lookups may belong to the same assignment. |

### Read the denominators

- `usable_pass_grades` excludes `unsure` in version 2. `unanswered` includes both explicit declines and invitations with no recorded response. Both missing and unsure answers widen `helpful_count_bounds_in_sample`. These are limits on a count within this sample. They say nothing about causation or statistical confidence in a larger population.
- `unranked_answers` counts answers without an inspected passage. An absent rank in `evidence_at_named_rank` means zero inspections at that rank. `returned_passages` counts results across eligible searches.
- The score contains aggregates and the digest. Only the host needs to resolve a rank back to a passage. Keep that capability, receipts, and invitations local under the owner’s retention and disclosure rules. Delete receipts at expiry.

## Invitation policy

The following study design requires a host collector and an in-session feedback action. The offline commands cannot enroll anyone, enforce daily limits, or collect a reply.

For a creator who opts into an intensive pilot, begin by inviting every eligible pass that used Field. Offer the question at completion without adding a turn. Count passes that ended too early to reply. Run a first diagnostic review after 100 usable grades or 14 days, whichever comes first.

While personal tuning continues, plan for 50 usable grades a week. Estimate eligible passes and use the yield from a comparable window. Fix the invitation probability before the next window starts.

```sh
python3 scripts/eval-field-retrieval.py plan --passes 100 --previous-invited 20 --previous-usable 14
```

At 14 usable grades in 20 invitations, the planner rounds up to 72 invitations for an expected 50.4 usable grades. With 40 passes available, inviting everyone yields an expected 28. Unknown yield starts with every eligible pass. For a shortfall, extend the window or improve the question.

<!-- claim[field.enrollment] -->
For ordinary installations the design starts with feedback off. Standard enrollment targets 1% of eligible passes and caps invitations at one per person per day across projects. Intensive enrollment is temporary and explicit. The host must record exclusions across projects and enforce duration and permissions.

Before a pilot, verify observation, claim proposal, retrieval, a grade during a pass, reopen, correction, and revocation on an authorized installation. Keep text search as a baseline for release guides and software reviews. Record outages, grade cost in fuel and tokens, project and workflow coverage, assignments, and distinct sources when independently observable. Keep synthetic checks and unsolicited failure reports out of the sample.

Use blinded, paired comparisons on held-out handoffs to test a change to ranking. Check missing-response bias and repeat the comparison outside the creator’s installation before changing defaults.

## Collect feedback on an enrolled host

<!-- claim[field.enrollment] -->
The local person starts one project window with `vapor field feedback enroll --stdin`. Supply a project, `mode` of `standard` or `intensive`, and `until` as an absolute Unix second within the next 14 days. The default is off. Replaying the same enrollment preserves its selection seed. Send `{"project":"example","mode":"off"}` to stop and erase that project's receipts, grades, and rank maps. While the window or its final summary remains, turn feedback off before you begin a different window. Standard and intensive enrollments have separate summaries.

<!-- claim[field.enrollment] -->
In an admitted Mission pass, use a fresh 32-character lowercase hex `lookup_id` for each logical `vapor field memory search --stdin` operation. Keep it through retries and pagination, including after reconnecting. Two intentional searches may have identical query text and distinct IDs. Legacy unkeyed reads remain available. Their pass appears under incomplete coverage because the host cannot distinguish a retry from a new lookup. A search from the person's own shell is outside this cohort.

<!-- claim[field.enrollment] -->
After using the results, you can run `vapor field feedback offer --stdin` with the project in the same pass. A returned invitation identifies the caller's lookup, the host receipt, its profile, the number returned, the expiry, and the number of eligible lookups in the pass. No invitation requires a response. If the pass performs another logical lookup or sees different results for a captured page, a previously offered sample becomes ineligible. An interrupted pass that never requested its invitation is visible in coverage. This API starts no agent or additional turn.

<!-- claim[field.grades] -->
Respond with `vapor field feedback grade --stdin` while the same pass and grant remain active and the pass can read the revisions it received.

<!-- watch[field.grades] -->
```json
{"project":"example","receipt_id":"0123456789abcdef0123456789abcdef","response":{"kind":"grade","usefulness":"helpful","rank":1,"evidence":"supported"}}
```

<!-- claim[field.grades] -->
Use `{"kind":"skip"}` to decline. An unchecked passage uses a null rank and `"unchecked"`. The first answer stands. An identical retry can recover its acknowledgment while authority remains current. Results must belong to the contiguous pages actually returned to the pass. The host checks access to the exact revisions it returned. A pass can read a pinned revision even after the person withdraws the observation in a later revision. The host rejects a grade from another pass, a revoked grant, an unreadable revision, an expired result, or a rank outside the returned pages.

<!-- claim[field.enrollment] -->
Standard enrollment targets 1% of passes and limits standard invitations to one per local host owner per UTC day across projects. Intensive enrollment targets all eligible passes. The uniform lookup draw uses the offline scorer's version 2 lookup priority with the host's private window seed. A standard window also applies its daily cap at the actual opportunity. Window size, expiry, grant loss, and missed opportunities can reduce observed coverage.

<!-- claim[field.coverage] -->
`vapor field feedback coverage --stdin` takes a project and returns aggregate counts, usefulness labels, local observed lookup latency, eligibility, and missing coverage. Unknown independent citations, work outcomes, and grading cost remain null. An agent's evidence label never establishes an independent citation or outcome. The read-only offline scorer continues to support historical version 1 and frozen version 2 cohorts. An unsolicited report cannot enter the sampled grade endpoint.

<!-- claim[field.coverage] -->
The rank map stays in local unsynced SQLite tables. Each receipt records the returned exact revision, sequence, and page order. A keyed equality check distinguishes query or grant changes without recording the query, body, or policy. Mapping access expires at the earliest of its data/grant deadlines, the window deadline, and 24 hours. Expired maps are cleared opportunistically in batches. At most 16 windows, 512 passes, 4,096 lookups, and 32 lookups per pass fit on one installation. Capacity exclusions, ambiguous reads, and observer failures leave ordinary search available.

<!-- claim[field.coverage] -->
At the deadline, the local person can read the final counts for 30 days. The host removes pass IDs, lookup IDs, source mappings, grades, and the window seed as it finalizes the summary. Explicit Off erases both active data and the final summary. If recording a lookup fails, the host stops collecting lookup records and issuing invitations for that window. Authorized searches continue.

<!-- claim[field.enrollment,field.export] -->
During an active intensive window, the local person can use `vapor field feedback export --stdin` to produce the published v2 cohort for the offline sampler and scorer. The host can export an empty cohort. It refuses an export if it finds more than one search profile, a pass it marked incomplete, a capacity exclusion, or a recording failure. A lookup can appear in the export even if a gap in the pages made it ineligible for an invitation. Its opaque IDs and independent sample seed allow the scorer to reproduce the selected lookup without revealing the collection key, project, run, query, source IDs, or text. The cohort may include an eligible pass that never reached its after-use opportunity. Use the host’s coverage report to see standard invitations and the effect of the daily limit.

### Replay the host’s sample

<!-- claim[field.export] -->
If your intensive export contains grades or declines, `sample` rejects it. Keep the export intact. Save it locally as `exported.json` and run these commands from the repository root. The pipe gives the sampler a copy without responses. The scorer reads the original.

<!-- watch[field.export] -->
```sh
digest=$(
  jq '.feedback = [] | .declined_ids = []' exported.json |
    python3 scripts/eval-field-retrieval.py sample |
    jq -er .cohort_digest
) &&
  python3 scripts/eval-field-retrieval.py score --cohort "$digest" < exported.json
```

<!-- watch[field.export] -->
Compare `sampled` and `answered` in the two reports. A pass that ended before it requested an invitation can appear in the replay alone. The scorer’s `unanswered` counts selected passes without a grade, including skips. The host’s `unknown` counts offers without a grade and adds `unsure` grades. A replay reconstructs the draw. To show that you fixed the sample before collecting grades, keep the digest and invitation list from that time.
