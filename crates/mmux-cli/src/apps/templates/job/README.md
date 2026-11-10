# {{name}}

A scheduled job (docs/apps.md §15): every machine labelled `{{name}}` runs `job.sh` on the
schedule in `app.toml` (`[roles.{{role}}]`), from its own mmuxd.

1. Edit `job.sh` (exit 0 = ok) and `schedule` in `app.toml`:
   - `cron`: `0 3 * * *` (5 fields), `@hourly`, `@daily`, `@weekly`, `@every 15m`
   - `tz`: `local` or an IANA name; `jitter`: each machine up to this late (fixed per machine)
   - `catch_up`: `once` | `skip` (runs missed while asleep or off)
   - `overlap`: `skip` | `queue` | `kill` (a run still going at the next fire)
   - `timeout`: the run's whole process group is stopped after this
2. `mmux fleet label <machine> {{name}}` for each machine it should run on.
3. `mmux apps install .` (consent shows the schedule in words).
4. `mmux apps jobs {{name}}` (next / last run per machine), `mmux apps run {{name}}.{{role}}`
   (now), `mmux apps logs {{name}}/{{role}}` (every run's output).
