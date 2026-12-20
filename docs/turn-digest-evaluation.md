# Evaluate turn and chapter decisions

A coding agent asks which audience to address. A different agent says its test runner is offline and Vapor has queued another attempt. Only the first agent needs an answer. Use the ten synthetic turns in this evaluation to check whether your summary helper can tell the difference.

```sh
python3 scripts/eval-turn-digests.py requests
python3 scripts/test-turn-digest-eval.py
```

The first command prints the input for each case. The second tests the scorer with hand-written answers. Both run locally without a model or personal trails.

## Give the helper one turn at a time

The [two conversations](../examples/turn-digests/cases.json) include a provider handoff, an automatic retry, a decision and its resolution, a change of objective, a blocked check, and a failed attempt. Give your candidate each emitted `instruction` and `input`. The scorer keeps the expected answers separate.

Save the results in `responses.json` as one object keyed by the case IDs. This excerpt shows one entry. Supply all ten before scoring.

```json
{
  "guide.2": {
    "starts_chapter": false,
    "chapter_title": "Restore the guide preset",
    "turn_summary": "The first exercise passed on a fresh checkout after the preset returned to the download.",
    "chapter_summary": "The exercise referred to a missing preset. Restoring it to the package fixed the guide.",
    "finalized_chapter": null,
    "outcome": "done",
    "asks": []
  }
}
```

A new provider can continue the same objective. Keep updating the chapter title and summary until the objective changes. At that boundary, put the previous chapter’s final `title` and `summary` in `finalized_chapter` and start a new chapter. Use `null` for the first turn and for continuations.

## Score the decisions

```sh
python3 scripts/eval-turn-digests.py score < responses.json
```

| Result | What to inspect |
| --- | --- |
| Exit 0 | The classifications and questions match the labels. There are ten outcomes and **eight** chapter decisions. Both first turns must open a chapter and neither adds to the boundary score. |
| Exit 1 | Look at `failed_cases`, `missed_asks`, and `false_asks`. Omitting the musician question in `guide.3` misses a decision. Copying the queued retry in `review.2` invents a need for action. |
| Exit 2 | Check the case IDs, field names, summary lengths, and chapter rules. Each question must appear verbatim in the response. A paraphrase can fail validation before scoring. |

## Compare how much a person would read

The `reading` object counts whitespace-separated words in the latest turns
and chapter summaries. If the two match exactly, the compact reader can
show the text once. `visible_words` adds both counts across cases and
subtracts one copy for each of those `identical_pairs`. A seven-word turn
and the same seven-word chapter contribute seven words. A different
four-word turn below that chapter contributes eleven.

This estimate covers the two generated summaries together in the compact
Mac reader. A newer reply excerpt can replace the latest summary. Check
`turn_words` separately for someone reading just the latest result.
Counts exclude titles, activity, question controls, expanded history and
original replies. A spacing or punctuation difference keeps both versions
visible. The reading estimate has no effect on the decision score.

## Check what the score misses

A fluent summary can reverse a decision and pass every length check. Compare summaries with their original turns and independent evidence such as test results. Each fixture supplies a human-written predecessor summary. To see whether errors accumulate, run a second pass with the helper’s own summaries carried forward in conversation order.

For an evaluation on personal work, keep labels on the owner’s host. Sample several kinds of work, including quiet turns. Report how many examples you judged, how much fuel the judge used, and where it disagreed with independent outcomes.

See the [one-call turn and chapter contract](https://github.com/vaportown/vapor-spec/blob/d424214fab169c1a7406677bc1036a18333ed745/behaviour/turns-and-summaries.md).
