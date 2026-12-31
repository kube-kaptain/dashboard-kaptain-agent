// SPDX-License-Identifier: MIT
// Copyright (c) 2025-2026 Kaptain contributors (Fred Cooke)
//
// A stand-in for everything the agent talks to: the cluster's api, the
// kubelet of every node, and the dashboard's api that takes its reports.
// Run by the checks in a container whose network the agent shares, so all
// three are at 127.0.0.1 for it and nothing listens on the host.
//
//   node cluster.mjs
//
// What it serves is set in its environment:
//
//   STAND_IN_OUT          where it writes what it was asked (default /out)
//   STAND_IN_CONTENT      the folder of the environment's content data: an
//                         index.yaml and its part-1.yaml (default /content-data)
//   STAND_IN_DEPLOYMENTS  how many Deployments nothing declares (default 3)
//   STAND_IN_REVISIONS    how many ReplicaSets each Deployment has, the last
//                         of them live (default 2)
//   STAND_IN_NODES        how many nodes the pods are spread over (default 1)
//   STAND_IN_OTHERS       how many pods of another namespace each node's
//                         stats hold as well (default 0)
//   STAND_IN_KUBELET      serve, refuse, or none for no kubelet (default none)
//   STAND_IN_CERTIFICATE  the kubelet's certificate and its key, as files
//   STAND_IN_KEY
//   STAND_IN_TOKEN        the token a report must come with
//
// The namespace it serves holds:
//
//   shop-web      a Deployment the content data declares, with two pods
//   app-0 ...     Deployments nothing declares, two pods each
//   by-hand       a ReplicaSet nothing owns, wanting 3 and with 2 ready
//
// and, of what the content data declares, no shop-worker and no shop-report.
// Each Deployment has its ReplicaSets, all but the last scaled to nought,
// each holding a pod template of a realistic size.
//
// What it writes:
//
//   requests.log  every request to the cluster's api and the dashboard's,
//                 with what it asked to be given and how it was answered
//   kubelet.log   every request to a kubelet, by the name it was asked for
//   report.json   the last report taken
//
// The cluster's api is plain HTTP, and so is the dashboard's. The kubelet is
// TLS, since what the agent makes of its certificate is what is checked.

import { appendFileSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createServer as createSecureServer } from 'node:https';
import { join } from 'node:path';

const setting = (name, otherwise) => process.env[name] || otherwise;
const OUT = setting('STAND_IN_OUT', '/out');
const CONTENT = setting('STAND_IN_CONTENT', '/content-data');
const DEPLOYMENTS = Number(setting('STAND_IN_DEPLOYMENTS', '3'));
const REVISIONS = Number(setting('STAND_IN_REVISIONS', '2'));
const NODES = Number(setting('STAND_IN_NODES', '1'));
const OTHERS = Number(setting('STAND_IN_OTHERS', '0'));
const KUBELET = setting('STAND_IN_KUBELET', 'none');
const TOKEN = setting('STAND_IN_TOKEN', '');
// The token a pod's service account gives the agent, which a kubelet wants.
const SERVICE_ACCOUNT_TOKEN = 'agent-token';
const NS = 'run-shop-test';
const CLUSTER_PORT = 8443;
const KUBELET_PORT = 10250;
// Every node is here, as far as the agent is told.
const NODE_ADDRESS = '127.0.0.1';

const NAMES = ['shop-web'];
for (let place = 0; place < DEPLOYMENTS; place++) NAMES.push('app-' + place);

const hash = (revision) => revision.toString(16).padStart(10, '0');
const live = (name) => name + '-' + hash(REVISIONS);
const podName = (name, place) => live(name) + '-p' + place;

function template(name) {
  const env = [];
  for (let each = 0; each < 40; each++) env.push({ name: 'SETTING_' + each, value: 'a value of some length for setting ' + each + ' of ' + name });
  const probe = { httpGet: { path: '/health', port: 8080 }, periodSeconds: 10, timeoutSeconds: 2, failureThreshold: 3 };
  return {
    metadata: { labels: { app: name, 'app.kubernetes.io/name': name, 'kaptain.org/project-name': name } },
    spec: {
      containers: [
        {
          name,
          image: 'registry.example.com/shop/' + name + ':1.2.3',
          env,
          ports: [{ containerPort: 8080, name: 'http' }],
          resources: { requests: { cpu: '250m', memory: '250M' }, limits: { memory: '500M' } },
          livenessProbe: probe,
          readinessProbe: probe,
          startupProbe: probe,
          volumeMounts: [
            { name: 'config', mountPath: '/configmap' },
            { name: 'tmp', mountPath: '/tmp' },
          ],
          securityContext: { readOnlyRootFilesystem: true, allowPrivilegeEscalation: false, capabilities: { drop: ['ALL'] } },
        },
      ],
      volumes: [
        { name: 'config', configMap: { name: name + '-config' } },
        { name: 'tmp', emptyDir: {} },
      ],
    },
  };
}

// What the cluster keeps on everything about who last changed which field:
// most of a ReplicaSet's metadata, and nothing the agent reads.
function managed() {
  return [
    {
      manager: 'kube-controller-manager',
      operation: 'Update',
      apiVersion: 'apps/v1',
      time: '2026-12-01T10:00:00Z',
      fieldsType: 'FieldsV1',
      fieldsV1: {
        'f:metadata': { 'f:annotations': { 'f:deployment.kubernetes.io/revision': {} }, 'f:labels': { 'f:app': {} } },
        'f:spec': { 'f:replicas': {}, 'f:selector': {}, 'f:template': { 'f:spec': { 'f:containers': {} } } },
      },
    },
  ];
}

function deployments() {
  return NAMES.map((name) => ({
    metadata: { name, namespace: NS, uid: 'd-' + name, creationTimestamp: '2026-11-01T10:00:00Z' },
    spec: { replicas: 2, selector: { matchLabels: { app: name } }, template: template(name) },
    status: { replicas: 2, updatedReplicas: 2, readyReplicas: 2, availableReplicas: 2, observedGeneration: 1 },
  }));
}

function replicaSet(name, revision) {
  const count = revision === REVISIONS ? 2 : 0;
  return {
    metadata: {
      name: name + '-' + hash(revision),
      namespace: NS,
      uid: 'rs-' + name + '-' + revision,
      creationTimestamp: '2026-11-01T10:00:00Z',
      labels: { app: name, 'pod-template-hash': hash(revision) },
      annotations: { 'deployment.kubernetes.io/revision': String(revision), 'deployment.kubernetes.io/desired-replicas': '2' },
      ownerReferences: [{ apiVersion: 'apps/v1', kind: 'Deployment', name, uid: 'd-' + name, controller: true }],
      managedFields: managed(),
    },
    spec: { replicas: count, selector: { matchLabels: { app: name } }, template: template(name) },
    status: { replicas: count, readyReplicas: count, availableReplicas: count, observedGeneration: 1 },
  };
}

const BY_HAND = {
  metadata: { name: 'by-hand', namespace: NS, uid: 'rs-by-hand', creationTimestamp: '2026-12-05T10:00:00Z' },
  spec: { replicas: 3, selector: { matchLabels: { app: 'by-hand' } }, template: template('by-hand') },
  status: { replicas: 3, readyReplicas: 2, availableReplicas: 2 },
};

function replicaSets() {
  const owned = [];
  NAMES.forEach((name) => {
    for (let revision = 1; revision <= REVISIONS; revision++) owned.push(replicaSet(name, revision));
  });
  return owned.concat([BY_HAND]);
}

// Each pod with the node it is on: the pods are dealt out over the nodes.
function placed() {
  const found = [];
  NAMES.forEach((name, index) => {
    for (let place = 0; place < 2; place++) found.push({ name, index, place, pod: podName(name, place), node: 'node-' + ((index * 2 + place) % NODES) });
  });
  return found;
}

function pods() {
  return placed().map(({ name, index, place, pod, node }) => {
    const spec = template(name).spec;
    spec.nodeName = node;
    return {
      metadata: {
        name: pod,
        namespace: NS,
        uid: 'p-' + pod,
        creationTimestamp: '2026-12-09T14:05:02Z',
        labels: { app: name, 'pod-template-hash': hash(REVISIONS) },
        ownerReferences: [{ apiVersion: 'apps/v1', kind: 'ReplicaSet', name: live(name), uid: 'rs-' + name + '-' + REVISIONS, controller: true }],
      },
      spec,
      status: {
        phase: 'Running',
        hostIP: NODE_ADDRESS,
        podIP: '10.1.' + index + '.' + (place + 2),
        startTime: '2026-12-09T14:05:03Z',
        conditions: [{ type: 'Ready', status: 'True' }],
        containerStatuses: [
          { name, ready: true, restartCount: 0, image: 'x', imageID: 'x', state: { running: { startedAt: '2026-12-09T14:05:03Z' } } },
        ],
      },
    };
  });
}

// What the metrics api says each pod is using: the same for a given pod
// every time, and different from one pod to the next.
function metrics() {
  return placed().map(({ name, index, place, pod }) => ({
    metadata: { name: pod, namespace: NS },
    timestamp: '2026-12-10T09:29:50Z',
    window: '15s',
    containers: [{ name, usage: { cpu: 100 + index * 10 + place + 'm', memory: 200 + index + 'M' } }],
  }));
}

const INDEX = readFileSync(join(CONTENT, 'index.yaml'), 'utf8');
const PART = readFileSync(join(CONTENT, 'part-1.yaml'), 'utf8');
const PART_NAME = INDEX.split('\n')
  .map((line) => line.trim())
  .filter((line) => line.indexOf('- kaptain-environment-content-data-') === 0)[0]
  .slice(2);
const configMap = (name, text) => ({ apiVersion: 'v1', kind: 'ConfigMap', metadata: { name, namespace: NS }, data: { 'content-data.yaml': text } });

const none = () => [];
const LISTS = {
  ['/apis/apps/v1/namespaces/' + NS + '/deployments']: ['apps/v1', 'DeploymentList', deployments],
  ['/apis/apps/v1/namespaces/' + NS + '/statefulsets']: ['apps/v1', 'StatefulSetList', none],
  ['/apis/apps/v1/namespaces/' + NS + '/daemonsets']: ['apps/v1', 'DaemonSetList', none],
  ['/apis/batch/v1/namespaces/' + NS + '/jobs']: ['batch/v1', 'JobList', none],
  ['/apis/batch/v1/namespaces/' + NS + '/cronjobs']: ['batch/v1', 'CronJobList', none],
  ['/api/v1/namespaces/' + NS + '/pods']: ['v1', 'PodList', pods],
  ['/api/v1/namespaces/' + NS + '/services']: ['v1', 'ServiceList', none],
  ['/api/v1/namespaces/' + NS + '/persistentvolumeclaims']: ['v1', 'PersistentVolumeClaimList', none],
  ['/apis/networking.k8s.io/v1/namespaces/' + NS + '/networkpolicies']: ['networking.k8s.io/v1', 'NetworkPolicyList', none],
  ['/apis/metrics.k8s.io/v1beta1/namespaces/' + NS + '/pods']: ['metrics.k8s.io/v1beta1', 'PodMetricsList', metrics],
};

function answer(response, log, line, code, body) {
  const text = Buffer.from(JSON.stringify(body));
  appendFileSync(join(OUT, log), line + ' -> ' + code + ' ' + text.length + ' bytes\n');
  response.writeHead(code, { 'Content-Type': 'application/json', 'Content-Length': text.length });
  response.end(text);
}

const NOT_FOUND = { kind: 'Status', apiVersion: 'v1', status: 'Failure', reason: 'NotFound', code: 404, message: 'not found' };

function cluster(request, response) {
  const url = new URL(request.url, 'http://stand-in');
  const accept = request.headers.accept || '';
  const line = request.method + ' ' + request.url + ' accept=[' + accept + ']';
  const say = (code, body) => answer(response, 'requests.log', line, code, body);

  if (request.method === 'POST') {
    const parts = [];
    request.on('data', (part) => parts.push(part));
    request.on('end', () => {
      if (url.pathname.indexOf('/api/v1/ingest/environments/') !== 0) return say(404, NOT_FOUND);
      const given = request.headers.authorization || '';
      const edge = request.headers['x-dashboard-kaptain-edge-key'];
      const noted = line + ' token=' + (given === 'Bearer ' + TOKEN ? 'right' : given ? 'wrong' : 'none') + ' edge-key=' + (edge ? edge : 'none');
      if (given !== 'Bearer ' + TOKEN) return answer(response, 'requests.log', noted, 418, { error: 'not known here' });
      writeFileSync(join(OUT, 'report.json'), Buffer.concat(parts));
      return answer(response, 'requests.log', noted, 200, { kept: 'changed' });
    });
    return undefined;
  }

  if (url.pathname === '/apis/apps/v1/namespaces/' + NS + '/replicasets') {
    if (accept.indexOf('PartialObjectMetadataList') !== -1) {
      const items = replicaSets().map((one) => ({ kind: 'PartialObjectMetadata', apiVersion: 'meta.k8s.io/v1', metadata: one.metadata }));
      return say(200, { kind: 'PartialObjectMetadataList', apiVersion: 'meta.k8s.io/v1', metadata: { resourceVersion: '1' }, items });
    }
    let items = replicaSets();
    const selector = url.searchParams.get('fieldSelector') || '';
    if (selector.indexOf('metadata.name=') === 0) items = items.filter((one) => one.metadata.name === selector.slice('metadata.name='.length));
    return say(200, { kind: 'ReplicaSetList', apiVersion: 'apps/v1', metadata: { resourceVersion: '1' }, items });
  }
  if (LISTS[url.pathname]) {
    const [apiVersion, kind, make] = LISTS[url.pathname];
    return say(200, { kind, apiVersion, metadata: { resourceVersion: '1' }, items: make() });
  }
  if (url.pathname === '/api/v1/namespaces/' + NS + '/configmaps/kaptain-environment-content-data') return say(200, configMap('kaptain-environment-content-data', INDEX));
  if (url.pathname === '/api/v1/namespaces/' + NS + '/configmaps/' + PART_NAME) return say(200, configMap(PART_NAME, PART));
  return say(404, NOT_FOUND);
}

// One pod's stats, as a kubelet gives them: far more than the agent reads.
function stats(name, namespace, ephemeral, claimed) {
  const volumes = [
    { time: '2026-12-10T09:29:10Z', name: 'kube-api-access-abcde', usedBytes: 12000, capacityBytes: 250000000, inodesFree: 1000, inodes: 1009, inodesUsed: 9 },
    { time: '2026-12-10T09:29:10Z', name: 'config', usedBytes: 8000, capacityBytes: 85000000000 },
  ];
  if (claimed !== null) {
    volumes.push({ time: '2026-12-10T09:29:10Z', name: 'data', usedBytes: claimed, capacityBytes: 10000000000, pvcRef: { name: 'data-' + name, namespace } });
  }
  const usage = { time: '2026-12-10T09:29:50Z', availableBytes: 60000000000, capacityBytes: 85000000000, usedBytes: ephemeral, inodesFree: 5000000, inodes: 5200000, inodesUsed: 120 };
  return {
    podRef: { name, namespace, uid: 'uid-' + name },
    startTime: '2026-12-09T14:05:03Z',
    containers: [
      {
        name: 'main',
        startTime: '2026-12-09T14:05:03Z',
        cpu: { time: '2026-12-10T09:29:50Z', usageNanoCores: 1234567, usageCoreNanoSeconds: 987654321 },
        memory: { time: '2026-12-10T09:29:50Z', usageBytes: 300000000, workingSetBytes: 280000000, rssBytes: 250000000 },
        rootfs: usage,
        logs: usage,
      },
    ],
    cpu: { time: '2026-12-10T09:29:50Z', usageNanoCores: 1234567 },
    memory: { time: '2026-12-10T09:29:50Z', usageBytes: 300000000, workingSetBytes: 280000000 },
    network: { time: '2026-12-10T09:29:50Z', name: 'eth0', rxBytes: 123456789, txBytes: 987654321 },
    'ephemeral-storage': usage,
    volume: volumes,
  };
}

// A node's stats. Every node says the same: the whole namespace, and pods
// of another one. Each pod's first of two has a volume claim. What a pod
// has on disk is worked out from which it is, so a check knows what to find:
//
//   ephemeral   1000000 + 1000 for each Deployment before its own + its place
//   its volume  4000000000 + 1 for each Deployment before its own
function summary() {
  const found = placed().map(({ index, place, pod }) => stats(pod, NS, 1000000 + index * 1000 + place, place === 0 ? 4000000000 + index : null));
  for (let other = 0; other < OTHERS; other++) found.push(stats('other-' + other, 'another-namespace', 5000000 + other, 7000000000));
  return { node: { nodeName: 'node' }, pods: found };
}

function kubelet(request, response) {
  const given = request.headers.authorization || '';
  const line = 'GET ' + request.url + ' host=[' + (request.headers.host || '') + '] token=' + (given === 'Bearer ' + SERVICE_ACCOUNT_TOKEN ? 'right' : given ? 'wrong' : 'none');
  const say = (code, body) => answer(response, 'kubelet.log', line, code, body);
  if (request.url !== '/stats/summary') return say(404, { message: 'not found' });
  if (given !== 'Bearer ' + SERVICE_ACCOUNT_TOKEN) return say(401, { message: 'Unauthorized' });
  if (KUBELET === 'refuse') {
    return say(403, { message: 'Forbidden (user=system:serviceaccount:' + NS + ':dashboard-kaptain-agent, verb=get, resource=nodes, subresource(s)=[stats])' });
  }
  return say(200, summary());
}

writeFileSync(join(OUT, 'requests.log'), '');
writeFileSync(join(OUT, 'kubelet.log'), '');
if (KUBELET !== 'none') {
  createSecureServer({ cert: readFileSync(process.env.STAND_IN_CERTIFICATE), key: readFileSync(process.env.STAND_IN_KEY) }, kubelet).listen(KUBELET_PORT, '0.0.0.0');
}
createServer(cluster).listen(CLUSTER_PORT, '0.0.0.0', () => {
  console.log('stand-in: ' + NAMES.length + ' Deployments of ' + REVISIONS + ' ReplicaSets on ' + NODES + ' node(s), kubelet ' + KUBELET);
  writeFileSync(join(OUT, 'ready'), '');
});
process.on('SIGTERM', () => process.exit(0));
