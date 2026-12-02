# host1 helpers

`ai1-watch.py` runs on host1 (installed as `~/.local/bin/ai1-watch`, units in `systemd/`):
hourly regression test of the ai1 speech stack and a daily advisory / up-to-date check. It changes nothing.
host3's `bin/cron/ai1-watch-report.py` (hourly timer) reads its `--status` over ssh and sends the emails.
Deploy: `scp bin/host1/ai1-watch.py host1:.local/bin/ai1-watch`; units to `~/.config/systemd/user/` then `systemctl --user enable --now ai1-watch-test.timer ai1-watch-daily.timer`.
