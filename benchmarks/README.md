# Does a hint point to the right report?

A public, retrieval-only test built from [SWE Context Bench](https://arxiv.org/abs/2602.08316).
It uses issue reports as artificial session notes. It does **not** score patches,
agent success or the meaning of the excerpt. No solution, code or repository
checkout is required. Ratings here are a proxy for topic selection.

| Probe | Query | Eligible archive | One credited answer |
| --- | --- | --- | --- |
| Same report | First line | Same repository, body only, at least 10 reports | Its own body, excluding verbatim title matches |
| Linked report | First line of a different report | Same repository, strictly earlier by `created_at`, title and body | The dataset's unique link to a distinct earlier report |

We interpret timestamps lacking a zone as UTC. For links we exclude ambiguous
target IDs, duplicates and shared or absent issue or PR URLs. Each archive entry
is a synthetic user marker and one reply. The database is temporary. The reader
sees neither the link nor a target patch. **Other** means a different ID, which
could still help. Rerun with the expected session excluded to measure how often
the method chooses something else without the labeled evidence. For the two
search baselines this is the first non-target result among the top two.

## Reproduce

Use the [pinned data revision](https://huggingface.co/datasets/jiayuanz3/SWEContextBench/tree/12c65bd15e2559bc808065565e941ee7bbbd008f/data).
Run from the checkout. [The script](reports.py) checks all three file digests and
prints only aggregate counts. DuckDB is needed only for this optional experiment.

```sh
folder=$(mktemp -d)
rev=12c65bd15e2559bc808065565e941ee7bbbd008f
base=https://huggingface.co/datasets/jiayuanz3/SWEContextBench/resolve/$rev/data
for part in Experience Related Relationship; do
  name=SWEContextBench_$part.parquet
  curl --fail --location "$base/$name" -o "$folder/$name"
done
uv run --locked --with duckdb==2.0.1 python benchmarks/reports.py "$folder" --split dev
```

Use `--split held-out` for the confirmation run or `--split all` for both.
The split is fixed by the parity of the sum of the query ID's UTF-8 bytes.
Even is development. The split separates queries, **not repositories**. The
same historical notes can appear as candidates for both splits.

`correct_excerpts` counts distinct matched terms visible as whole words in the
returned text on correct selections only. `identifiers` is the subset marked as
code identifiers by the query parser. `complete` counts excerpts showing all
matched terms. `characters` counts the text, including omission markers. This
measures the SDK response before a CLI byte budget is applied.

To compare a different Brain checkout with the same measurement code, prefix
the command with `PYTHONPATH=/path/to/that/checkout/src`. For the passage
comparison in [#17](https://github.com/thehumanworks/brain/pull/17), compare
`eebbb4a` and `5833d10` on `--split all` and sum each counter across both probes.

## Development baseline at `702ee7b`

| Probe | Method | Correct | Other | Silent | Other when withheld |
| --- | --- | ---: | ---: | ---: | ---: |
| Same, 373 | Search all words | 38 | 1 | 334 | 1 |
| | Search any word | 304 | 66 | 3 | 369 |
| | Recall | 132 | 2 | 239 | 8 |
| Linked, 53 | Search all words | 1 | 2 | 50 | 2 |
| | Search any word | 22 | 28 | 3 | 48 |
| | Recall | 4 | 3 | 46 | 3 |

The same-report probe covers 21 repositories and up to 302 notes. The linked
probe covers 25 repositories and up to 280 notes. A title can be genuinely
underspecified. A silent answer is preferable to introducing a distractor.

**Promotion rule** • Develop on even IDs. Freeze one candidate before scoring
odd IDs. Across both held-out probes combined, require more correct selections
with no increase in either other column relative to the baseline. Keep the
[synthetic evidence and abstention tests](../tests/test_recall.py) green as well.
Report both probes separately so a trade-off stays visible.
