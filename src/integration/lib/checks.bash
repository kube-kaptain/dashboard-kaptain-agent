#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2025-2026 Kaptain contributors (Fred Cooke)
#
# What every check has to hand. A check is a script in checks/, run on the
# host by run. It sources this first, says what the stand-in is to serve,
# brings it and the agent up, and says what it expects of what the agent
# asked for, reported and said. A thing not as expected is said and counted
# and the check goes on, so one run says everything that is wrong.
#
# Runs on the host (macOS bash 3.2 up): no bash 4 features.
# Sources: do not execute directly.
# shellcheck disable=SC2034,SC2119,SC2120 # Read, and given arguments, by the checks
set -uo pipefail

integration="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo="$(cd "${integration}/../.." && pwd)"
# shellcheck source=src/integration/config.bash
source "${integration}/config.bash"

CHECK="$(basename "${0}")"
# Where a check keeps what was asked, reported and said, for reading afterwards.
OUT="${INTEGRATION_OUT:-${repo}/kaptain-out/integration}/${CHECK}"
CONTAINER_RUNTIME="${CONTAINER_RUNTIME:-podman}"
STAND_IN="dashboard-kaptain-agent-integration-stand-in"
AGENT="dashboard-kaptain-agent-integration-agent"
PROBES="http://127.0.0.1:${PORT}"

# The released schemas, as this repo holds them, and the version they are.
SPEC_DIR="${repo}/src/schemas/dashboard-kaptain-api"
SPEC_VERSION="$(cat "${SPEC_DIR}/version")"

# The namespace the stand-in serves, which is the environment's name, and
# what the environment's content data declares: the small one the agent's
# own tests read.
NAMESPACE="run-shop-test"
CONTENT="${repo}/src/rust/fixtures/content-data/small"
# The agent's token, as its Secret holds it, and the last report it sent.
TOKEN="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
REPORT="${OUT}/report.json"

# What the stand-in is to serve. A check sets what it wants otherwise before
# cluster_up. stand-in/cluster.mjs says what each means.
DEPLOYMENTS=3
REVISIONS=2
NODES=1
OTHERS=0
# none, serve or refuse
KUBELET="none"
# by-name, by-address or other-authority: see certificates
CERTIFICATE="by-name"

# How the agent is set up. A check sets what it wants otherwise before
# agent_up.
SAMPLE_PERIOD_SECONDS=3
# Whether the agent has a service account to ask the nodes as.
SERVICE_ACCOUNT="false"
EDGE_KEY="none"

failures=0
mkdir -p "${OUT}"

# <what is held to> <what it is> <what it is expected to be>
check() {
  if [[ "$2" == "$3" ]]; then
    echo "  ok: $1"
  else
    echo "  FAILED: $1 (wanted [$3], got [$2])"
    failures=$((failures + 1))
  fi
}

# A figure worth reading that is not a pass or a fail. run shows these under
# a check that passed.
figure() {
  echo "      $*"
}

agent_log() {
  "${CONTAINER_RUNTIME}" logs "${AGENT}" 2>&1
}

# The end of a check: its exit says whether everything held.
finish() {
  if [[ ${failures} -gt 0 ]]; then
    echo "--- the end of the agent's log"
    agent_log | tail -15
    exit 1
  fi
  exit 0
}

down() {
  "${CONTAINER_RUNTIME}" rm -f "${AGENT}" "${STAND_IN}" > /dev/null 2>&1 || true
}

leave() {
  if [[ "${KEEP}" == "true" ]]; then
    echo "      left up: the agent in ${AGENT}, the stand-in in ${STAND_IN}, what they wrote in ${OUT}"
  else
    down
  fi
}
trap leave EXIT

# The agent image under test.
agent_image() {
  if [[ -n "${AGENT_IMAGE}" ]]; then
    echo "${AGENT_IMAGE}"
    return 0
  fi
  local kind
  case "$(uname -m)" in
    arm64 | aarch64) kind="arm64" ;;
    *) kind="amd64" ;;
  esac
  cat "${repo}/kaptain-out/docker-linux-${kind}/config/DockerImageFullUri" 2> /dev/null
}

# One certificate for a kubelet: <name> <authority> <what it is for>
signed() {
  local certs="${OUT}/certs"
  printf 'subjectAltName=%s\nextendedKeyUsage=serverAuth\n' "$3" > "${certs}/$1.ext"
  openssl req -new -nodes -newkey rsa:2048 -keyout "${certs}/$1.key" -out "${certs}/$1.csr" -subj "/CN=kubelet" > /dev/null 2>&1
  openssl x509 -req -in "${certs}/$1.csr" -CA "${certs}/$2-ca.crt" -CAkey "${certs}/$2-ca.key" -CAcreateserial \
    -out "${certs}/$1.crt" -days 30 -extfile "${certs}/$1.ext" > /dev/null 2>&1
}

# Two authorities and three certificates a kubelet might have, made afresh
# for the run and kept nowhere else:
#
#   cluster-ca        the cluster's authority, which the agent is given
#   other-ca          another, which it is not
#   by-name           signed by the cluster's, for each node's name
#   by-address        signed by the cluster's, for the nodes' address alone
#   other-authority   for both, and signed by the other authority
certificates() {
  local certs="${OUT}/certs" authority names="DNS:node-0" node
  mkdir -p "${certs}"
  for authority in cluster other; do
    cat > "${certs}/${authority}-ca.cnf" << CNF
[req]
distinguished_name = name
x509_extensions = authority
prompt = no
[name]
CN = the stand-in ${authority} authority
[authority]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
CNF
    openssl req -x509 -new -nodes -newkey rsa:2048 -config "${certs}/${authority}-ca.cnf" \
      -keyout "${certs}/${authority}-ca.key" -out "${certs}/${authority}-ca.crt" -days 30 > /dev/null 2>&1
  done
  for node in 1 2 3 4 5 6 7 8 9 10 11; do
    names="${names},DNS:node-${node}"
  done
  signed by-name cluster "${names}"
  signed by-address cluster "IP:127.0.0.1"
  signed other-authority other "${names},IP:127.0.0.1"
  if [[ ! -s "${certs}/by-name.crt" || ! -s "${certs}/by-address.crt" || ! -s "${certs}/other-authority.crt" ]]; then
    echo "  FAILED: the certificates could not be made. Is openssl on PATH?"
    exit 1
  fi
}

# The stand-in: the cluster's api, the kubelets and the dashboard's api, in
# one container. The agent shares its network, so its probes are published
# here.
cluster_up() {
  down
  rm -f "${OUT}/ready" "${OUT}/report.json"
  certificates
  "${CONTAINER_RUNTIME}" run -d --name "${STAND_IN}" -p "127.0.0.1:${PORT}:8080" \
    -v "${integration}/stand-in:/stand-in:ro" -v "${CONTENT}:/content-data:ro" -v "${OUT}/certs:/certs:ro" -v "${OUT}:/out" \
    -e STAND_IN_DEPLOYMENTS="${DEPLOYMENTS}" -e STAND_IN_REVISIONS="${REVISIONS}" -e STAND_IN_NODES="${NODES}" -e STAND_IN_OTHERS="${OTHERS}" \
    -e STAND_IN_KUBELET="${KUBELET}" -e STAND_IN_CERTIFICATE="/certs/${CERTIFICATE}.crt" -e STAND_IN_KEY="/certs/${CERTIFICATE}.key" \
    -e STAND_IN_TOKEN="${TOKEN}" \
    "${STAND_IN_IMAGE}" node /stand-in/cluster.mjs > /dev/null || {
    echo "  FAILED: the stand-in did not start"
    exit 1
  }
  local tries=0
  until [[ -f "${OUT}/ready" ]]; do
    tries=$((tries + 1))
    if [[ ${tries} -ge 60 ]]; then
      echo "  FAILED: the stand-in did not come up"
      "${CONTAINER_RUNTIME}" logs "${STAND_IN}" 2>&1 | tail -15
      exit 1
    fi
    sleep 0.5
  done
}

# What a pod of the agent is given: its ConfigMap, its Secret, a way to the
# cluster, and, where it has one, its service account.
mounts() {
  mkdir -p "${OUT}/configmap" "${OUT}/secret" "${OUT}/kube" "${OUT}/sa"
  printf '%s' "http://127.0.0.1:8443" > "${OUT}/configmap/api-url"
  printf '%s' "${SAMPLE_PERIOD_SECONDS}" > "${OUT}/configmap/sample-period-seconds"
  printf '%s' 21 > "${OUT}/configmap/retention-days"
  printf '%s' none > "${OUT}/configmap/do-not-probe"
  printf '%s' true > "${OUT}/configmap/record-termination-message-on-restart"
  printf '%s' none > "${OUT}/configmap/api-ca.pem"
  printf '%s' 1 > "${OUT}/configmap/worker-threads"
  printf '%s' "${TOKEN}" > "${OUT}/secret/token"
  printf '%s' "${EDGE_KEY}" > "${OUT}/secret/edge-key"
  printf '%s' agent-token > "${OUT}/sa/token"
  cp "${OUT}/certs/cluster-ca.crt" "${OUT}/sa/ca.crt"
  cp "${OUT}/certs/cluster-ca.crt" "${OUT}/kube/ca.crt"
  cat > "${OUT}/kube/config" << KUBE
apiVersion: v1
kind: Config
clusters:
  - name: stand-in
    cluster:
      server: http://127.0.0.1:8443
      certificate-authority: /kube/ca.crt
contexts:
  - name: stand-in
    context: { cluster: stand-in, user: agent }
current-context: stand-in
users:
  - name: agent
    user: { token: not-a-token }
KUBE
}

# Start the agent, as it runs when deployed: read-only, with every
# capability dropped. Any arguments go to the container runtime, before the
# image.
agent_up() {
  local image
  image="$(agent_image)"
  if [[ -z "${image}" ]]; then
    echo "  FAILED: no agent image to check. Build one here (kaptain build), or name one in INTEGRATION_AGENT_IMAGE"
    exit 1
  fi
  mounts
  "${CONTAINER_RUNTIME}" rm -f "${AGENT}" > /dev/null 2>&1 || true
  if [[ "${SERVICE_ACCOUNT}" == "true" ]]; then
    set -- -v "${OUT}/sa:/sa:ro" -e DASHBOARD_AGENT_SERVICE_ACCOUNT_DIR=/sa "$@"
  fi
  "${CONTAINER_RUNTIME}" run -d --name "${AGENT}" --network "container:${STAND_IN}" --read-only --cap-drop ALL \
    -v "${OUT}/configmap:/configmap:ro" -v "${OUT}/secret:/secret:ro" -v "${OUT}/kube:/kube:ro" \
    -e KUBECONFIG=/kube/config -e DASHBOARD_AGENT_NAMESPACE="${NAMESPACE}" -e DASHBOARD_AGENT_VERSION=under-check "$@" "${image}" > /dev/null || {
    echo "  FAILED: the agent did not start"
    exit 1
  }
}

# How many reports the stand-in has taken.
reported() {
  grep -c '^POST .* -> 200 ' "${OUT}/requests.log" 2> /dev/null || true
}

# Wait until so many reports have been taken in all, for up to a minute.
rounds() {
  local tries=0
  until [[ "$(reported)" -ge "$1" ]]; do
    tries=$((tries + 1))
    if [[ ${tries} -ge 120 ]]; then
      echo "  FAILED: waited a minute for ${1} report(s), and the stand-in took $(reported)"
      agent_log | tail -15
      exit 1
    fi
    sleep 0.5
  done
}

# Wait until so many more have been taken than have been so far.
more_rounds() {
  rounds $(($(reported) + $1))
}

# Something about each pod in the last report, declared or not, as a jq
# expression of a pod: prints one line a pod.
pods() {
  jq -r "[.units[].workloads[], .orphans[]] | map(.pods // []) | add | .[] | $1" "${REPORT}"
}

# The stand-in and the agent, and the agent's first report taken.
all_up() {
  cluster_up
  agent_up
  rounds 1
}

# A probe's status: readiness or liveness.
probe() {
  curl -s -o /dev/null -w '%{http_code}' "${PROBES}/$1"
}

# What the agent asked the cluster for, each thing once: the method and the
# address, without what it was answered.
asked() {
  sed 's/ accept=.*//' "${OUT}/requests.log" | sort -u
}

# Hold the last report to the spec.
valid_report() {
  if check-jsonschema --schemafile "${SPEC_DIR}/spec-dashboard-kaptain-api-report-${SPEC_VERSION}.json" "${REPORT}" > "${OUT}/validate-report.txt" 2>&1; then
    echo "  ok: the report is a valid report"
  else
    echo "  FAILED: the report is not a valid report"
    head -20 "${OUT}/validate-report.txt"
    failures=$((failures + 1))
  fi
}

# A line of the agent's own account of itself, from a container that shares
# its processes, since its own image has nothing to read it with: VmRSS (the
# memory it holds, in kB), VmHWM (the most it has held), Threads.
of_itself() {
  "${CONTAINER_RUNTIME}" run --rm --pid "container:${AGENT}" --entrypoint grep "${STAND_IN_IMAGE}" "$1" /proc/1/status 2> /dev/null | awk '{print $2}'
}
