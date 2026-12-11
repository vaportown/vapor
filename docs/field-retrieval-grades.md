# Grade a sample of Field retrievals

This offline evaluator takes a frozen, local cohort from one project, time window and retrieval profile. It selects invitations and scores optional responses. The host collector and agent feedback action are separate integration work. The commands run on Python 3 with no dependencies or model calls.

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
