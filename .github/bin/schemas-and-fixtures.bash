#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2025-2026 Kaptain contributors (Fred Cooke)
#
# schemas-and-fixtures.bash - preTaggingTests hook: make sure the schemas
# the agent is written to are the released ones, and that what its tests
# read and write is what those schemas accept.
#
#   1. Downloads the environment content data schemas at the pinned version
#      and checks the committed copies against them.
#   2. Does the same for the dashboard api schemas.
#   3. Checks every content data fixture against its schemas.
#   4. Checks the report the tests build against the report schema.
#
# Inputs (environment variables): see the four scripts.
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

"${SCRIPT_DIR}/download-and-enforce-environment-content-data-schemas.bash"
echo ""
"${SCRIPT_DIR}/download-and-enforce-dashboard-kaptain-api-schemas.bash"
echo ""
"${SCRIPT_DIR}/verify-fixtures-on-schemas.bash"
echo ""
"${SCRIPT_DIR}/verify-report-on-schema.bash"
