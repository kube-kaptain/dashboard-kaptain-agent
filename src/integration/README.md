# Integration Checks

The agent runs as it is shipped, in its image, against a stand-in for
everything it talks to: the cluster's api, the kubelet of every node, and the
dashboard's api that takes its reports.

The unit tests in `src/rust` hand the agent's own code what a cluster would
say and test what it makes of it. That is fast and is part of the build, but
nothing in it is a connection. What the agent asks a cluster for and how
much comes back, what it makes of a kubelet's certificate, whether its token
goes where it should and nowhere else, what it says when it is refused, and
how much memory all of it takes: these checks are where that is found.

They are not part of the build. Run them by hand when a change touches what
the agent reads, how it connects, or what it holds in memory.


## What It Needs

- `podman` or `docker` on the host. Set `CONTAINER_RUNTIME` to choose between
  them.
- `curl`, `jq`, `openssl` and `check-jsonschema` on the host. The checks ask
  the agent's probes with the first, read its report with the second, make
  the kubelets' certificates with the third, and hold the report to the
  spec's schema with the fourth.
- An agent image to check. By default it is the one the last `kaptain build`
  here made, so build first. Name another in `INTEGRATION_AGENT_IMAGE`.
- An image with node in it for the stand-in to run in, pinned in
  `config.bash` and pulled on first use.

Nothing is installed for any of this, on the host or in the repo, and
nothing but the agent's probes listens on the host.


## Running It

From the root of the repo:

```bash
# Every check
src/integration/run

# One check, or a few, by name, with or without the number in front
src/integration/run disk-use
src/integration/run 10-report kubelet-trouble

# The agent against a namespace of a size, and the memory it reached
src/integration/run measure

# The unit tests alone, with no network, in the image a build compiles in
src/integration/run unit
```

It exits 0 when everything passed and 1 when anything did not.

A full run of the checks takes about a minute and a half, most of it waiting
for the agent to go round: it reports every three seconds here, and a check
waits for two or three reports each time it starts it.

Each check prints `PASS` or `FAIL`, how long it took, and how many things it
held the agent to. A failed one prints what did not hold, what it got
instead, and the end of the agent's log. Some print figures as well, which
are for reading and are not a pass or a fail:

```
PASS  10-report (29s, 25 held)
      a report of 3785 bytes, 3 taken
      refused, it says: could not report, will try again: the api would not let this agent in. [...]
PASS  20-reads (10s, 9 held)
      37 ReplicaSets listed in 29904 bytes, and the one read whole is 4582 bytes
PASS  30-disk-use (13s, 13 held)
      each node's stats: 20279 bytes, for 13 pods
PASS  40-kubelet-trouble (41s, 16 held)
      an unknown authority: no disk use from 1 node (node-0): invalid peer certificate: UnknownIssuer
      nothing listening: no disk use from 1 node (node-0): Connection refused (os error 111)

4 check(s), 0 failed.
```

`measure` runs the agent for five reports against a bigger namespace, with
every node answering for its disk use, and says the memory it reached and
what it read to reach it:

```
61 Deployments of two pods and 10 ReplicaSets each, on 3 node(s) whose stats each hold 100 other pods as well

After 5 reports the agent is running
  memory:  25040 kB held, 26876 kB at the most
  threads: 1
What it read each round, in bytes:
  the Deployments, whole:              273103
  the ReplicaSets, names and owners:   503266
  the pods, whole:                     576459
  the pods' use:                       23866
  each node's stats:                   346820
What it sent: a report of 49412 bytes, with 122 pods, 122 of them with disk use
```

The memory is by the agent's own process's account, and is what a pod's
memory limit is held against. It moves a little from run to run, so read it
across a few. To hold the agent to a limit while it works, as a pod's would:

```bash
INTEGRATION_LIMIT=50m src/integration/run measure
```


## What Is Checked

| Check | What it holds the agent to |
|---|---|
| `10-report` | It starts, passes its probes, and reports every period. The report is one the spec accepts: the environment, what is declared and whether it was found, what nothing declares, each pod with what it asks for and uses. Every report goes with the agent's token, and with the edge key in its own header where there is one. Refused, it says why, goes on trying and stays alive. |
| `20-reads` | Everything it asks the cluster for is in its own namespace, with no secrets, and is exactly the list the check holds. It changes nothing. ReplicaSets are asked for as names and owners alone, and whole only the ones nothing owns. The content data's part is read once, not every round. Asked to stop, it ends well. |
| `30-disk-use` | Each node its pods are on is asked for its stats, by name, as the agent's service account. Every pod has its disk use, and its volume's where it has a claim. Pods of other namespaces in a node's stats are not reported. The same with more nodes than are asked at once. |
| `40-kubelet-trouble` | A kubelet whose certificate names only its address is still read. One whose certificate the cluster's authority did not sign is asked nothing, so the agent's token is not sent to it. One that refuses, and one that is not there, give nothing. Each time the agent says why once, not every round, and reports all the same without disk use. |


## The Stand-In

`stand-in/cluster.mjs` is the cluster's api, every node's kubelet and the
dashboard's api in one, and says at its top what it serves: a namespace with
one Deployment the environment declares and so many it does not, each with
its ReplicaSets and two pods, and one ReplicaSet nothing owns. What the
environment declares is the small content data the agent's own tests read,
in `src/rust/fixtures/content-data/small`, which also declares two workloads
the namespace does not have.

It runs in a container, and the agent shares that container's network, as
if every node and both apis were on the agent's own machine. So the
kubelets are at the port a kubelet is always at, which the agent cannot be
told to change, without anything of the host's being in the way.

It writes down every request it gets, and that is most of what the checks
read: what was asked for, how it was asked, and how much went back.

The kubelets' certificates are made afresh for each check with `openssl`,
with two authorities to sign them, and are kept only in `kaptain-out`.
`certificates` in `lib/checks.bash` says which is which.


## Working By Hand

To run a check and leave the stand-in and the agent up afterwards:

```bash
INTEGRATION_KEEP=true src/integration/run disk-use
podman logs -f dashboard-kaptain-agent-integration-agent
curl -s http://127.0.0.1:8872/readiness
src/integration/run down
```

A check always starts from nothing, so anything left up is removed by the
next one.


## What Is Kept

Under `kaptain-out/integration/`:

- `<check>.log`: every line the check said, passed or not
- `<check>/`: `requests.log` and `kubelet.log`, which are what the stand-in
  was asked, `report.json`, the last report it took, and what the agent was
  given to run with: its `configmap`, `secret`, `kube` and `sa` folders and
  the `certs`
- `measure/` and `unit.log`, from those two

Where a check starts the agent more than once, these are of the last time.

`kaptain-out` is wiped by a build. Copy out anything worth keeping.


## If A Run Was Interrupted

`src/integration/run down` removes the two containers, whose names begin
`dashboard-kaptain-agent-integration-`. It is safe to run when nothing is up.


## Settings

In `config.bash`, each with an environment variable to override it for one
run:

| Variable | What it is | Default |
|---|---|---|
| `INTEGRATION_PORT` | Where the agent's probes answer, on this machine alone | `8872` |
| `INTEGRATION_AGENT_IMAGE` | The agent image under test | The one the last build here made |
| `INTEGRATION_STAND_IN_IMAGE` | The image the stand-in runs in: any with node 22 or later | Our node build image, pinned |
| `INTEGRATION_KEEP` | `true` leaves the stand-in and the agent up when a check ends | `false` |
| `INTEGRATION_DEPLOYMENTS` | For `measure`: how many Deployments nothing declares | `60` |
| `INTEGRATION_REVISIONS` | For `measure`: how many ReplicaSets each has | `10` |
| `INTEGRATION_NODES` | For `measure`: how many nodes the pods are on | `3` |
| `INTEGRATION_OTHERS` | For `measure`: pods of another namespace in each node's stats | `100` |
| `INTEGRATION_LIMIT` | For `measure`: the memory the agent is held to | None |


## How It Is Put Together

- `run` is the only thing to run, on bash 3.2 up. It runs each script in
  `checks/` in turn and says how each ended.
- A check is a bash script that sources `lib/checks.bash`. It sets what the
  stand-in is to serve and how the agent is set up, brings both up, waits
  for reports, and says what it expects of the stand-in's logs, the last
  report and the agent's own log.
- The agent is given what a pod of it is given, as files: its ConfigMap, its
  Secret, a kubeconfig that points at the stand-in, and, where the check
  wants it to ask the nodes, a service account's token and authority.
- The agent runs as it does when deployed: read-only, with every capability
  dropped.


## Adding A Check

A check is an executable bash script in `checks/`, named with a number to
order it. It runs on the host, so keep it to bash 3.2.

```bash
#!/usr/bin/env bash
# What this holds the agent to.
# shellcheck source=src/integration/lib/checks.bash
source "$(dirname "${BASH_SOURCE[0]}")/../lib/checks.bash"

DEPLOYMENTS=10
KUBELET="serve"
SERVICE_ACCOUNT="true"
all_up
rounds 2

check "every pod is reported" "$(pods '.name' | wc -l | tr -d ' ')" "22"
check "the agent has nothing to say about disk use" "$(agent_log | grep -c 'disk use')" "0"
valid_report

finish
```

`check` takes what is held to, what it is, and what it is expected to be.
Unlike a test, a check goes on after something does not hold, so one run says
everything that is wrong. `lib/checks.bash` says what the rest do.


## What It Does Not Do

- The cluster is a stand-in. It answers the lists the agent asks for and
  nothing else: no watches, no paging, no permissions. What a real cluster's
  api refuses the agent is not checked here.
- The stand-in's cluster api is plain HTTP. Only the kubelets are TLS.
- Nothing is probed: the stand-in's namespace has no Services.
- The dashboard's api is a stand-in that takes any report with the right
  token. Whether the real api accepts the report is checked by holding it to
  the spec's schema, and by the api's own checks, which push a copy of the
  report the agent's tests build.
- The namespace stands still. Nothing here rolls out, restarts or goes away
  between one round and the next.
