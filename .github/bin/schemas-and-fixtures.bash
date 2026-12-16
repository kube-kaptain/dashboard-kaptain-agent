#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2025-2026 Kaptain contributors (Fred Cooke)
#
# schemas-and-fixtures.bash - preTaggingTests hook: make sure the schemas
# the agent is written to are the released ones, and that what its tests
# read is what those schemas accept.
#
#   1. Downloads the environment content data schemas at the pinned version
#      and checks the committed copies against them.
#   2. Checks every content data fixture against those schemas.
#
# Inputs (environment variables): see the two scripts.
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

"${SCRIPT_DIR}/download-and-enforce-environment-content-data-schemas.bash"
echo ""
"${SCRIPT_DIR}/verify-fixtures-on-schemas.bash"
