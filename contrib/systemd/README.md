# bonsai refresh units

A systemd **user** timer that runs `bonsai --author system refresh` every 60 s
for one Trunk. The refresh is a mechanical mirror: it writes only
`artifact-arrived` for live-tracked sources, under the `system` actor. An agent
never runs it and never authors a mirror arrival.

Install one instance per Trunk (only `projects` initially):

```sh
cp bonsai-refresh@.service bonsai-refresh@.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now bonsai-refresh@projects.timer
journalctl --user -u bonsai-refresh@projects.service -f
```

`ExecStart` points at the installed Rust binary (`~/.local/bin/bonsai`); edit it
to the absolute path from `command -v bonsai` if yours lives elsewhere — systemd
does not run a login shell.

Smoke test: `systemctl --user start bonsai-refresh@projects.service`, then
`journalctl --user -u bonsai-refresh@projects.service -n 20`.

A dead timer is visible: `bonsai --trunk projects tracked --stale` reports
`behind` / `source-gone` / `unresolvable`, and the journal shows the last run.
The timer never crosses Trunks; run one instance per store.
