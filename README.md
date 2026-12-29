# Dashboard Kaptain Agent

Dashboard agent that is deployed once per env to scan and send data to the API
for later display.


## Secrets

Access credentials for the API so the agent can send its reports.

| Token                           | Description                                       |
|---------------------------------|---------------------------------------------------|
| `DashboardKaptainAgent/Token`   | Says which environment this is, 64 hex characters |
| `DashboardKaptainAgent/EdgeKey` | The key the api's gateway asks for, or `none`     |

The token can be generated with `openssl rand -hex 32`, and the SHA-256 hash of
the token goes in the api's digests list keyed against this environment's name.
The edge key is for the api protection bundle, if you don't use it just store
the plain word `none` in the secret.


## Configuration

| Token                                                         | Default                  | Description                                         |
|---------------------------------------------------------------|--------------------------|-----------------------------------------------------|
| `DashboardKaptainAgent/ApiUrl`                                | No default, **required** | Where reports go: `https://dashboard.example.com`   |
| `DashboardKaptainAgent/SamplePeriodSeconds`                   | `60`                     | How often the namespace is read and reported        |
| `DashboardKaptainAgent/RetentionDays`                         | `21`                     | How long the api keeps this environment's history   |
| `DashboardKaptainAgent/DoNotProbe`                            | `none`                   | Services never to connect to, by name               |
| `DashboardKaptainAgent/RecordTerminationMessageOnRestart`     | `true`                   | Whether a restart's termination message is reported |
| `DashboardKaptainAgent/ApiCaPem`                              | `none`                   | An extra certificate authority to trust for the api |
| `DashboardKaptainAgent/WorkerThreads`                         | `1`                      | How many threads the agent works on                 |
| `DashboardKaptainAgent/CpuRequest`                            | `10m`                    | CPU requested                                       |
| `DashboardKaptainAgent/Memory`                                | `50Mi`                   | Memory requested, and the limit                     |
| `DashboardKaptainAgent/EphemeralStorage`                      | `60Mi`                   | Scratch disk requested, and the limit               |
| `DashboardKaptainAgent/EnvironmentDockerRegistryAndNamespace` | `ghcr.io/kube-kaptain`   | Where the image is pulled from                      |

Notes:

* ApiUrl typically does not include the path but must include the protocol.
* Services in `DoNotProbe` are separated by commas or spaces.


## Disk Use

Disk use is not in the cluster's api. Each node's kubelet has it, so the agent
asks every node that one of its pods is on, as its own service account.

That takes the one permission the agent has outside its namespace: `get` on
`nodes/stats`, in a ClusterRole and ClusterRoleBinding both named
`<environment>.dashboard-kaptain-agent`. A node's stats cover every pod on it,
so the agent can see the names and use of pods in other namespaces.

Each kubelet's certificate is checked against the cluster's own authority, and
that cannot be turned off. Where a node refuses, does not answer, or has a
certificate the cluster did not sign, the agent says so once in its log and
reports without disk use for that node's pods.
