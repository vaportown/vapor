# Grade a sample of Field retrievals

This offline evaluator takes a frozen, local cohort from one project, time window and retrieval profile. It selects invitations and scores optional responses. The local host can collect receipts and after-use judgments for an explicitly enrolled project. The commands run on Python 3 with no dependencies or model calls.

## Invitation policy

For the creator’s enrolled installation, start by inviting every eligible pass that used Field. Pick one logical lookup uniformly within that pass, including empty results. Collect the optional grade at an existing completion opportunity. A pass ending before it can respond counts toward missing coverage. Record all eligible lookup counts under local policy. The first diagnostic review is due at 100 usable grades or day 14, whichever comes first. A usable grade has a specific usefulness label. Keep both unsure and skipped in the denominators. A separate technical feedback action can flag individual failures at any time.

After the first review, plan each week for 50 usable grades while active personal tuning is worthwhile. Estimate eligible pass volume and use the prior comparable window’s usable grades divided by invitations. Lock the invitation probability for the next window. The planner rounds invitations up and caps them at the available passes. Unknown yield starts with every eligible pass. A projected shortfall calls for a longer window or a more useful grade prompt, without extra agent turns. Track coverage by project, workflow and assignment, alongside grade cost and passes that could never respond. Bias from missing responses still needs independent checks.

Ordinary installations start with feedback off. Standard feedback targets 1% of eligible passes with a maximum of one invitation per person per day across projects. Intensive collection is an explicitly chosen, temporary enrollment. Host policy implements rates, caps, duration and permissions; the offline evaluator validates a frozen sample. A creator-only ranking gain needs separate validation before applying it more widely.

```sh
python3 scripts/eval-field-retrieval.py plan --passes 100 --previous-invited 20 --previous-usable 14
```

The planner forecasts 72 invitations and 50.4 usable grades for that example. With only 40 passes at the same yield, all 40 invitations produce an expected 28 grades. These are planning expectations. Evaluate ranking changes with blinded, paired held-out handoffs.

## Cohort formats

For pass sampling, set `version` to 2 and include an opaque `pass_id` on every receipt. `sample_size` counts distinct passes. The scorer reports both eligible lookups and eligible passes, and counts usable pass grades. Use a trusted, host-assigned ID per original pass and deduplicate logical retries before export. The pass ID and membership are bound to the cohort digest. Version 1 below remains available for uniform lookup sampling. Keep these estimands separate. If reporting a lookup-level rate from the pass sample, its per-lookup inclusion probability is the pass inclusion probability divided by that pass's eligible lookup count; any weighted estimate also needs to address missing responses.

Prepare one row per eligible logical search, including empty results. The host assigns an opaque ID and collapses retries. Freeze the complete cohort, sample size and a fresh random 128-bit seed before seeing any grades. Compare the saved cohort digest before scoring. The evaluator assumes a trusted exporter. Keep different retrieval profiles and biased diagnostic samples in separate runs.

```json
{
  "version": 1,
  "seed": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "sample_size": 1,
  "receipts": [{
    "id": "00000000000000000000000000000001",
    "result_count": 2,
    "latency_ms": 31,
    "cited": true,
    "task_outcome": "corrected"
  }],
  "feedback": []
}
```

```sh
python3 scripts/eval-field-retrieval.py sample < cohort.json > invitations.json
python3 scripts/eval-field-retrieval.py score --cohort "$(jq -r .cohort_digest invitations.json)" < graded-cohort.json
```

For each invited ID, ask the consuming agent once, after it has used the results or finished the pass. “Did the retrieval help with this work? If you checked a passage, which rank did you check, and did it support the statement you used it for?” Skipping is allowed. In the graded copy of the cohort, add answers to `feedback` and explicit declines to the optional `declined_ids` array. Leave an invitation without a recorded response out of both arrays. Each sampled ID may occur at most once across the two.

```json
[{"id":"00000000000000000000000000000001","usefulness":"helpful","rank":2,"evidence":"partial"}]
```

| Field | Meaning |
| --- | --- |
| usefulness | Choose `helpful`, `irrelevant`, `misleading`, `missing` (needed evidence absent), or `unsure`. An empty result can support a useful abstention. |
| rank and evidence | Use the one-based returned rank for `supported`, `partial`, or `unsupported`. Use null with `unchecked`. The consuming agent reports this judgment. Independent source verification is a separate measure. |
| cited | A trace witnessed use of a returned reference (true), witnessed a complete pass without that citation (false), or has incomplete evidence (null). |
| task_outcome | An independently observed `accepted`, `corrected`, `failed`, or null. This is contextual information per retrieval. Several searches may serve the same assignment. |

The report counts eligible, sampled, answered and missing grades separately. The lower and upper helpful counts show what is possible among sampled receipts if every missing or uncertain answer went one way or the other. These bounds describe nonresponse in the sample. They do not establish causality, a population confidence interval or a reason to change defaults. The latency percentiles use nearest rank over the whole eligible cohort.

The [feedback schema](field-retrieval-feedback.schema.json) describes one answer. The scorer also checks its rank against the original result count and its membership in the frozen sample. A missing rank in `evidence_at_named_rank` has zero checked passages. `unranked_answers` counts the answered invitations that inspected none. `unanswered` includes recorded declines and invitations with no recorded response. `returned_passages` sums results across eligible searches. Citation counts describe searches, so a single search that cites several passages counts once. Delayed outcomes enter this format when independently witnessed by the freeze. Leave an unavailable outcome null.

Start the on-device pilot after an installed host has demonstrated an authorized observation, a proposed claim, retrieval, one in-band grade, reopen, correction and revocation. Keep baseline text searches available for the release-guide and software-review work. Track observer outages, incremental Fuel and tokens, project coverage, distinct assignments and root sources alongside the score when independently measured. Keep synthetic access checks and unsolicited diagnostic grades out of pilot denominators.

In version 2, both commands report the pass sampling fraction as an exact numerator and denominator, or null for an empty cohort. Conditional on selecting a pass with L lookups, each of its lookups has a 1/L chance of selection. The invitation list gives each invited lookup’s overall inclusion probability across both stages as the pass sampling fraction divided by L. These probabilities describe the frozen cohort. A trusted host must separately record cap exclusions and all projects under the same person’s daily limit. The score includes no lookup or pass IDs.

Input is limited to 8 MiB and 10,000 receipts. Both the seed and IDs have exactly 32 lowercase hexadecimal digits. Emit opaque, random receipt IDs. Never encode query text, source paths, endpoints, sign-in names, content hashes or transcript excerpts in an ID. Keep cohort inputs and the capability to resolve a rank locally under the owner's retention and disclosure rules. The score output contains aggregates and the cohort digest. Delete the local receipts when their retention period expires.

## Collect feedback on an enrolled host

The local person starts one project window with `vapor field feedback enroll --stdin`. Supply a project, `mode` of `standard` or `intensive`, and `until` as an absolute Unix second within the next 14 days. The default is off. Replaying the same enrollment preserves its selection seed. Send `{"project":"example","mode":"off"}` to stop and erase that project's receipts, grades and rank maps. Beginning a different window requires an explicit stop. Standard and intensive enrollments have separate summaries.

In an admitted Mission pass, use a fresh 32-character lowercase hex `lookup_id` for each logical `vapor field memory search --stdin` operation. Keep it through retries and pagination, including after reconnecting. Two intentional searches may have identical query text and distinct IDs. Legacy unkeyed reads remain available. Their pass appears under incomplete coverage because the host cannot distinguish a retry from a new lookup. A search from the person's own shell is outside this cohort.

At an existing after-use opportunity in the same pass, run `vapor field feedback offer --stdin` with the project. A returned invitation identifies the caller's lookup, the host receipt, its profile, the number returned, the expiry, and the number of eligible lookups in the pass. No invitation requires a response. If the pass performs another logical lookup or sees different results for a captured page, a previously offered sample becomes ineligible. An interrupted pass that never requested its invitation is visible in coverage. This API starts no agent or additional turn.

Respond with `vapor field feedback grade --stdin` while the same pass, grant and source revisions remain current. For example:

```json
{"project":"example","receipt_id":"0123456789abcdef0123456789abcdef","response":{"kind":"grade","usefulness":"helpful","rank":1,"evidence":"supported"}}
```

Use `{"kind":"skip"}` to decline. An unchecked passage uses a null rank and `"unchecked"`. The first answer stands. An identical retry can recover its acknowledgment while authority remains current. Results must belong to the contiguous pages actually returned to the pass. Source withdrawal, conflicting or expired results, foreign passes and forged ranks cannot produce an accepted grade.

Standard enrollment targets 1% of passes and limits standard invitations to one per local host owner per UTC day across projects. Intensive enrollment targets all eligible passes. The uniform lookup draw uses the offline scorer's version 2 lookup priority with the host's private window seed. A standard window also applies its daily cap at the actual opportunity. Window size, expiry, grant loss and missed opportunities can reduce observed coverage.

`vapor field feedback coverage --stdin` takes a project and returns aggregate counts, usefulness labels, local observed lookup latency, eligibility and missing coverage. Unknown independent citations, work outcomes and grading cost remain null. An agent's evidence label never establishes an independent citation or outcome. The read-only offline scorer continues to support historical version 1 and frozen version 2 cohorts. An unsolicited report cannot enter the sampled grade endpoint.

The rank map stays in local unsynced SQLite tables. Each receipt records the returned exact revision, sequence and page order. A keyed equality check distinguishes query or grant changes without recording the query, body or policy. Mapping access expires at the earliest of its data/grant deadlines, the window deadline and 24 hours. Expired maps are cleared opportunistically in batches. At most 16 windows, 512 passes, 4,096 lookups and 32 lookups per pass fit on one installation. Capacity exclusions, ambiguous reads and observer failures leave ordinary search available.

At the deadline, the local person can still read the final counts for 30 days. The host removes pass IDs, lookup IDs, source mappings, grades and the window seed as it finalizes the summary. Explicit Off erases both active data and the final summary. An observer failure prevents further sampling in that window. The CLI continues to serve ordinary permitted results.

During an active intensive window, the local person can use `vapor field feedback export --stdin` to produce the published v2 cohort for the offline sampler and scorer. Export requires one search profile and complete, identifiable observations. Its opaque IDs and independent sample seed allow the scorer to reproduce the selected lookup without revealing the collection key, project, run, query, source IDs or text. The cohort may include an eligible pass that never reached its after-use opportunity. Compare the scorer's invitations with the host's actual offered and unanswered counts. Standard enrollment uses its real opportunity and daily cap and is reported through coverage.
