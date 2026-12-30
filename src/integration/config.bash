#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2025-2026 Kaptain contributors (Fred Cooke)
#
# What the integration checks run on. Sourced by run and by every check, on
# the host, so nothing here that bash 3.2 does not have.
# shellcheck disable=SC2034 # Every one of these is read by what sources this

# Where the agent's probes answer, on this machine alone.
PORT="${INTEGRATION_PORT:-8872}"

# The agent image under test. Left empty, it is the one the last build here
# made for this machine's kind of processor, which that build wrote down.
AGENT_IMAGE="${INTEGRATION_AGENT_IMAGE:-}"

# The image the stand-in runs in: any with node 22 or later. This is the one
# our node builds run in, pinned, and to be moved on by hand.
STAND_IN_IMAGE="${INTEGRATION_STAND_IN_IMAGE:-ghcr.io/kube-kaptain/image/image-node-pnpm:24.22.3.1@sha256:560f514a9174d3f585feb02387c261591ad4fcaf5638c9f0bb51a0db9ae86c00}"

# true leaves the stand-in and the agent up when a check ends, to be looked
# at by hand. "run down" removes them.
KEEP="${INTEGRATION_KEEP:-false}"

# What "run measure" has the stand-in serve: so many Deployments nothing
# declares, of two pods each, with so many ReplicaSets each, spread over so
# many nodes whose stats each hold so many pods of another namespace as well.
# And the memory the agent is held to while it works, as a container runtime
# takes it (50m, say), or none.
MEASURE_DEPLOYMENTS="${INTEGRATION_DEPLOYMENTS:-60}"
MEASURE_REVISIONS="${INTEGRATION_REVISIONS:-10}"
MEASURE_NODES="${INTEGRATION_NODES:-3}"
MEASURE_OTHERS="${INTEGRATION_OTHERS:-100}"
MEASURE_LIMIT="${INTEGRATION_LIMIT:-}"
