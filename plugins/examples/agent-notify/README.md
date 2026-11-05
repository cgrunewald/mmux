# agent-notify

A hook bundle: when an agent on a node starts waiting for you (`agent.state`
with `state = "blocked"`), it sends `notify.agent` (the event JSON) to the Mac.

```sh
mmux push plugins/examples/agent-notify --hosts atlas,forge
mmux relay allow '* -> mac topic:notify.*'   # this hook's notify.agent reaches the Mac
mmux listen 'notify.agent' --json            # on the Mac
```

1. `agent.state` reaches hooks on the node itself without any relay rule (local
   dispatch). It reaches the Mac's bus only with the relay rule
   `* -> mac topic:agent.*` (deny by default; `mmux relay allow '* -> mac topic:agent.*'`).
2. The app does not need either rule: agent state reaches it over the control
   connection.
3. At most 10 `agent.state` signals per second per node; working/idle flips
   are coalesced (latest per pane), `blocked`, `done` and gone never are.
