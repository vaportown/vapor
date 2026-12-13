# Evaluate turn and chapter decisions

Run the ten synthetic turns as an acceptance check for a proposed turn helper. Two conversations cover a provider handoff, an automatic retry, an explicit decision, its resolution, a change of objective, a blocked validation and a terminal failure. Each request supplies the current turn and the earlier chapter summaries a reader could have seen by then. It sends no model request and reads no personal trails.

```sh
python3 scripts/eval-turn-digests.py requests
python3 scripts/eval-turn-digests.py score < responses.json
```

Give the requests to the candidate under evaluation. Store its responses in a JSON object keyed by the supplied case IDs. An output has the following shape.

```json
{
  "starts_chapter": false,
  "chapter_title": "Restore the guide preset",
  "turn_summary": "The guide check passed after the preset was restored.",
  "chapter_summary": "Traced the guide failure to a missing preset, restored it, and verified the first exercise.",
  "finalized_chapter": null,
  "outcome": "done",
  "asks": []
}
```

The command checks summary lengths, turn outcomes, chapter openings and outstanding asks. Each ask must quote the turn's response. It reports missed asks and false asks separately. The first turn always opens a chapter and its compulsory boundary contributes nothing to the accuracy denominator. A mismatch exits with status 1. An invalid or incomplete response set exits with status 2. The test fixture used to verify the scorer contains hand-authored answers.

Passing these cases establishes behavior on this corpus. The scorer checks summary shape, not whether the prose faithfully captures meaning. Each case supplies an annotated predecessor summary. A separate sequential evaluation should feed back the helper's own previous output to measure error accumulation. For an evaluation on personal work, keep labels on the person's host, sample across kinds of work, include quiet turns, and compare a judge with independent outcomes such as test results where available. Report sample counts, judge Fuel and disagreements.

When the objective changes, open a chapter with a title and summary of its own. Return the previous chapter's final `title` and `summary` together in `finalized_chapter`. Set this field to `null` for the first turn and for turns that continue a chapter. Each chapter keeps one title and summary. The helper replaces them as work progresses.

See the [one-call turn and chapter contract](https://github.com/vaportown/vapor-spec/blob/d424214fab169c1a7406677bc1036a18333ed745/behaviour/turns-and-summaries.md).
