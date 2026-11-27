# HANDOFF c9x-opussheetpub (Opus, claude-ksr, host3 -> host2) updated 2026-11-27 00:55 UTC
Track: Revit sheet PDF export fidelity (rvt-sheets), oracle passes over 195 public sample sheets. Queue: c3x-c9x-opussheetpub-queue.md (items 1-46).
## State
- rvt-sheets master = 187e1e5 (host2 ~/c9x-sheetpub-wt). PASS 11 done on it: ~/c7x-sheetpub-work/cmp (192 rows; 3 missing: Arch Link 266823/266837, Snowdon Electrical 1673435 -> re-render with --only before recording). vs pass 10: Snowdon all up (Plumbing 81.2 -> 85.3), drops rme E101 -1.1, rst_basic S202 -2.0/-0.8/-0.7, S-1.0 -0.9/-0.6, Commercial A-04 -0.9 (hatch merge losses).
- Branch c9x-tagloc = ed8dc02 (worktree host2 ~/c9x-sheetpub-work/wtab), 9 commits over 187e1e5. A/B 4 (ab4/cmp, compare tools/ab4.py): M601 +15.9 (2022/2023), E205 +5.8, E201 +3.3, P403 +3.2; BUT words drop on Snowdon covers (E000/M000/P000/G000/G100 -10 words each) and HVAC plans (M106/M206 -19). NOT MERGED until attributed (switches: RVT_NOTE_WRAP_K, RVT_NOTE_BREAKWORD, RVT_NOTE_WRAP_MARGIN, RVT_CELL_FONTSIZE_FLAG, RVT_TITLE_FONTSIZE_FLAG, RVT_SCHED_HDRINSET, RVT_TAG_HEADLOC_*, RVT_TAG_LINKROOM_SKIP).
## Steps to finish
1. Attribute A/B 4 drops (r30: M106 + M000 with each switch off; word diff tools/wm.py-style), fix, rerun the dropped sheets.
2. Merge c9x-tagloc into master after suite (pytest in worktree), record pass 11 + pass 12 with ~/demo-state/bin/sheetpdf-record, label 'pass11 rvt-sheets 187e1e5'.
3. Then queue 46 (P101 dashed grid copies).
Rules: one host2 job at a time, RVT_CORE_NOCACHE=1, commit locally only, no em dashes.
