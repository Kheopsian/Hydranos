# End-to-end behaviour checks

`e2e.py` starts one Hydranos container from an image, drives its HTTP API the
way the web UI does, and checks what a user would see. Every check has a time
budget: a check that gives the right answer but runs over its budget fails.
That is how a slow regression gets caught.

These checks are about behaviour, not scale. The scale numbers and the
comparison with other clients are in `tools/scale` (branch `perf/scale-bench`).

## Running

Needs Docker and Python 3.10+. Standard library only.

```powershell
python tools/e2e/e2e.py --image <image> --work /path/to/e2e-work
python tools/e2e/e2e.py --list
python tools/e2e/e2e.py --image <image> --work /path/to/e2e-work --only pin_unpin
```

`--only` also runs the setup and upload checks the chosen ones build on.

`--work` holds the container's volumes and each run's report, outside the
repository. `--keep` leaves the container running afterwards for inspection.
The report is `<work>/run-<stamp>/report/report.md`, with `results.json` beside it.

## What is checked

The checks share one running Hydranos, in order, the way one user's session
does. Corpus: 50 clean torrents with their payload on disk, one with a flipped
byte (corrupt), one with no payload (missing), and one garbage file. All
single-file, 64 KiB each, generated deterministically.

| Area | Checks |
|---|---|
| Start | cold start to `/api/startup` ready; setup code opens the first account |
| Auth | no key and wrong key get 401; right password logs in, wrong one refused |
| Add | one upload listed with its hash; duplicate not added twice; garbage refused; 50 in one batch; a faulty mix |
| Hash checks | clean torrents reach `seeding`; corrupt and missing ones reach `downloading` and never `seeding` |
| Control | pause and resume one; bulk stop and start over 50; verify (recheck) returns to seeding |
| Organise | category create, assign and filter; pin and unpin; tags read back |
| Data | file list and `.torrent` export match the upload byte for byte; hoard stats match the list |
| Remove | delete drops the torrent and keeps its payload on disk |
| Restart | after a container restart the same torrents are back, seeding ones still seeding |
| Misc | categories create/list/delete; `/metrics` answers with the key |

Expected states (`downloading` for the faulty pair) are what this build does
with no peers present. A change in those states fails the check on purpose.

## Budgets

Each budget is a few times the time measured on a 16-core Windows host with
Docker Desktop (the latest baseline run is in [`BASELINE.md`](BASELINE.md)).
A check over its budget is reported as `SLOW` and counts as a failure. Budgets
for work that depends on the disk (hash checks, the restart) are wider than
the ones for API calls.
