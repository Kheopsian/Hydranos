# e2e baseline

First all-pass run of tools/e2e/e2e.py against hydranos-bench:main-3580dd92 (main at 3580dd92, Hydranos 4.10.0), Windows 10, Docker Desktop, 16 cores. Budgets in the table were set from this run, a few times each measured time.

# Hydranos e2e behaviour run

```
image: hydranos-bench:main-3580dd92
started: 2026-11-21 21:20:12
host: win32 16
corpus: 50 clean, 1 corrupt, 1 missing, 1 garbage, 64 KiB each
container_kept: False
```

| check | result | seconds | budget | note |
|---|---|---:|---:|---|
| cold_start_ready | pass | 1.94 | 60 | container up and /api/startup says ready |
| setup_creates_owner | pass | 0.55 | 5 | setup code from the log opens the first account, key works |
| auth_refuses_without_key | pass | 0.01 | 3 | no key or a wrong key gets 401 |
| login_password | pass | 0.48 | 3 | right password logs in, wrong one is refused |
| upload_one_torrent | pass | 0.04 | 3 | one .torrent is added and listed with its info hash |
| upload_duplicate_refused | pass | 0.02 | 3 | the same torrent again is not added twice |
| upload_garbage_refused | pass | 0.01 | 3 | bytes that are not a torrent are refused, nothing added |
| batch_upload_50 | pass | 1.22 | 10 | 50 torrents in one request, all listed |
| batch_upload_faulty_mix | pass | 0.07 | 10 | a corrupt and a missing-payload torrent are added but not seeding |
| checks_finish_clean_seeding | pass | 0.34 | 60 | clean torrents (payload already on disk) hash-check to seeding |
| checks_flag_faults | pass | 0.02 | 60 | corrupt and missing torrents go downloading, never seeding |
| pause_resume_one | pass | 0.03 | 5 | pause then resume one torrent, state follows |
| bulk_pause_resume_50 | pass | 0.03 | 10 | a bulk stop and start over 50 selected torrents |
| category_assign_and_filter | pass | 0.03 | 5 | a new category is assigned and the page filters by it |
| files_and_export | pass | 0.02 | 3 | file list matches the torrent, and the .torrent exports byte for byte |
| pin_unpin | pass | 0.04 | 3 | pin a torrent, it is in the pinned list; unpin it, it is gone |
| tags_set_and_read | pass | 0.02 | 3 | tags set on a torrent are read back on the list |
| hoard_stats_consistent | pass | 0.01 | 3 | stats count the torrents the list shows |
| verify_recheck | pass | 0.52 | 30 | verify on a healthy torrent passes through checking back to seeding |
| remove_keeps_payload | pass | 0.03 | 5 | removing a torrent drops it from the list, not its files |
| restart_keeps_state | pass | 2.11 | 60 | after a container restart the same torrents are back, still seeding |
| categories_crud | pass | 0.02 | 5 | create, list, delete a category |
| metrics_answer | pass | 0.00 | 3 | /metrics answers with the key |

Totals: pass 23
