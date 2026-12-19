#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2025-2026 Kaptain contributors (Fred Cooke)
#
# verify-report-on-schema.bash - Check that the report the agent writes is
# one the released report schema accepts.
#
# The agent's tests build a whole report and hold it to the one kept in
# src/rust/fixtures/report. So that file is what the agent sends, and it is
# checked here against the report schema of the pinned version. A report
# the api would refuse fails the build, and not an environment.
#
# The report must also say it is of the pinned version, so the agent never
# says one version and is written to another.
#
# No report kept there fails: nothing checked proves nothing.
#
# Inputs (environment variables):
#   SCHEMA_VALIDATION_COMMAND - The schema validation plugin, provided by the build
#
# Required tools: jq.
#
set -euo pipefail

SCHEMA_VALIDATION_COMMAND="${SCHEMA_VALIDATION_COMMAND:?SCHEMA_VALIDATION_COMMAND is required - provided by the build}"

SCHEMAS_DIR="src/schemas/dashboard-kaptain-api"
FIXTURES_DIR="src/rust/fixtures/report"

SCHEMA_VERSION=$(cat "${SCHEMAS_DIR}/version")
REPORT_SCHEMA="${SCHEMAS_DIR}/spec-dashboard-kaptain-api-report-${SCHEMA_VERSION}.json"
REPORT_API_VERSION="kaptain.org/dashboard-report/${SCHEMA_VERSION}"

if [[ ! -f "${REPORT_SCHEMA}" ]]; then
  echo "ERROR: ${REPORT_SCHEMA} is not there: run .github/bin/download-and-enforce-dashboard-kaptain-api-schemas.bash" >&2
  exit 1
fi

failures=0
reports=0
for report in "${FIXTURES_DIR}"/*.json; do
  [[ -f "${report}" ]] || continue
  reports=$((reports + 1))
  if "${SCHEMA_VALIDATION_COMMAND}" "${REPORT_SCHEMA}" "${report}" > /dev/null 2>&1; then
    echo "  accepted: ${report}"
  else
    echo "  ERROR: refused: ${report}"
    "${SCHEMA_VALIDATION_COMMAND}" "${REPORT_SCHEMA}" "${report}" || true
    failures=$((failures + 1))
  fi
  said=$(jq -r '.apiVersion' "${report}")
  if [[ "${said}" == "${REPORT_API_VERSION}" ]]; then
    echo "  says ${said}: ${report}"
  else
    echo "  ERROR: says ${said} and the schema pinned is ${REPORT_API_VERSION}: ${report}"
    failures=$((failures + 1))
  fi
done

if [[ ${reports} -eq 0 ]]; then
  echo "ERROR: no report under ${FIXTURES_DIR}" >&2
  exit 1
fi

if [[ ${failures} -gt 0 ]]; then
  echo "ERROR: ${failures} problem(s) with the reports against schema version ${SCHEMA_VERSION}" >&2
  exit 1
fi
echo "Every report is accepted by schema version ${SCHEMA_VERSION}, and says so"
