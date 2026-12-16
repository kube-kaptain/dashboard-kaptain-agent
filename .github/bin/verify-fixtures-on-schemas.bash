#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2025-2026 Kaptain contributors (Fred Cooke)
#
# verify-fixtures-on-schemas.bash - Check that the content data the agent's
# tests read is content data the released schemas accept.
#
# The reader in src/rust/src/declared.rs is tested on the documents under
# src/rust/fixtures/content-data. A reader proved on documents no build
# would ever write proves nothing, so every one of them is checked here
# against the schema its apiVersion names: an index against the index
# schema, a part against the part schema.
#
# A fixture folder with no index, or no part, fails: a set of fixtures that
# leaves one of the two out is not a record.
#
# Inputs (environment variables):
#   SCHEMA_VALIDATION_COMMAND - The schema validation plugin, provided by the build
#
set -euo pipefail

SCHEMA_VALIDATION_COMMAND="${SCHEMA_VALIDATION_COMMAND:?SCHEMA_VALIDATION_COMMAND is required - provided by the build}"

SCHEMAS_DIR="src/schemas/environment-content-data"
FIXTURES_DIR="src/rust/fixtures/content-data"

SCHEMA_VERSION=$(cat "${SCHEMAS_DIR}/version")
INDEX_SCHEMA="${SCHEMAS_DIR}/spec-environment-content-data-schema-index-${SCHEMA_VERSION}.json"
PART_SCHEMA="${SCHEMAS_DIR}/spec-environment-content-data-schema-part-${SCHEMA_VERSION}.json"

for schema in "${INDEX_SCHEMA}" "${PART_SCHEMA}"; do
  if [[ ! -f "${schema}" ]]; then
    echo "ERROR: ${schema} is not there: run .github/bin/download-and-enforce-environment-content-data-schemas.bash" >&2
    exit 1
  fi
done

failures=0

check() {
  local schema="$1"
  local fixture="$2"
  if "${SCHEMA_VALIDATION_COMMAND}" "${schema}" "${fixture}" > /dev/null 2>&1; then
    echo "  accepted: ${fixture}"
  else
    echo "  ERROR: refused: ${fixture}"
    "${SCHEMA_VALIDATION_COMMAND}" "${schema}" "${fixture}" || true
    failures=$((failures + 1))
  fi
}

sets=0
for set_dir in "${FIXTURES_DIR}"/*/; do
  [[ -d "${set_dir}" ]] || continue
  sets=$((sets + 1))
  echo "${set_dir}"

  if [[ ! -f "${set_dir}index.yaml" ]]; then
    echo "  ERROR: no index.yaml"
    failures=$((failures + 1))
  else
    check "${INDEX_SCHEMA}" "${set_dir}index.yaml"
  fi

  parts=0
  for part in "${set_dir}"part-*.yaml; do
    [[ -f "${part}" ]] || continue
    parts=$((parts + 1))
    check "${PART_SCHEMA}" "${part}"
  done
  if [[ ${parts} -eq 0 ]]; then
    echo "  ERROR: no part"
    failures=$((failures + 1))
  fi
done

if [[ ${sets} -eq 0 ]]; then
  echo "ERROR: no fixtures under ${FIXTURES_DIR}" >&2
  exit 1
fi

if [[ ${failures} -gt 0 ]]; then
  echo "ERROR: ${failures} problem(s) with the content data fixtures" >&2
  exit 1
fi
echo "Every content data fixture is accepted by schema version ${SCHEMA_VERSION}"
