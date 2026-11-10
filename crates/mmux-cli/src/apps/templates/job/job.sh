#!/bin/sh
# {{name}}/{{role}}: one run. stdout/stderr go to `mmux apps logs {{name}}/{{role}}`; exit 0 = ok.
# MMUX_JOB_TRIGGER: scheduled | caught_up | manual | queued; MMUX_JOB_SLOT_MS: the slot (wall ms);
# MMUX_APP_STATE: this app's data dir on the machine (kept across runs and versions).
set -eu
echo "{{name}} run ($MMUX_JOB_TRIGGER) on $MMUX_NODE at $(date)"
