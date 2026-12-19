#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2025-2026 Kaptain contributors (Fred Cooke)
#
# download-and-enforce-dashboard-kaptain-api-schemas.bash - Download the
# dashboard api schemas and enforce no drift
#
# The api takes reports from agents, reads its own config, and answers a UI
# with an overview and a grid. Each of the four has a schema, released
# together as the spec-dashboard-kaptain-api image.
#
# Pulls that image for the version declared in
# src/schemas/dashboard-kaptain-api/version, takes the four schemas out of it,
# and copies them into src/schemas/dashboard-kaptain-api/. The files already
# have the version in their names, so they are copied as they are. The image
# is never run: its files are taken from a container that is made and never
# started.
#
# Verifies with git that the committed schemas match the release exactly.
# Locally a difference is a warning. On a build server it fails the build.
#
# This is the agent's copy of how buildon-github-actions gets the schemas it
# is written to. The agent writes only the report. The version here says
# which shape of report it writes, and moves together with
# src/rust/src/report.rs.
#
# Inputs (environment variables):
#   IMAGE_BUILD_COMMAND - podman or docker (default: podman)
#   BUILD_MODE          - local, or anything else for a build server (default: local)
#   OUTPUT_SUB_PATH     - Build output directory (default: kaptain-out)
#
set -euo pipefail

SCHEMAS_DIR="src/schemas/dashboard-kaptain-api"
VERSION_FILE="${SCHEMAS_DIR}/version"

IMAGE_BUILD_COMMAND="${IMAGE_BUILD_COMMAND:-podman}"
OUTPUT_SUB_PATH="${OUTPUT_SUB_PATH:-kaptain-out}"

if [[ ! -f "${VERSION_FILE}" ]]; then
  echo "ERROR: Schema version file not found: ${VERSION_FILE}" >&2
  exit 1
fi

SCHEMA_VERSION=$(cat "${VERSION_FILE}")
if [[ -z "${SCHEMA_VERSION}" ]]; then
  echo "ERROR: Schema version file is empty" >&2
  exit 1
fi

SCHEMA_IMAGE="ghcr.io/kube-kaptain/spec/spec-dashboard-kaptain-api:${SCHEMA_VERSION}"
echo "Dashboard api schema version: ${SCHEMA_VERSION}"
echo "Schema image: ${SCHEMA_IMAGE}"

# One schema for each document, each already versioned in its filename
EXPECTED_SCHEMAS=(
  "spec-dashboard-kaptain-api-report-${SCHEMA_VERSION}.json"
  "spec-dashboard-kaptain-api-config-${SCHEMA_VERSION}.json"
  "spec-dashboard-kaptain-api-overview-${SCHEMA_VERSION}.json"
  "spec-dashboard-kaptain-api-grid-${SCHEMA_VERSION}.json"
)

STAGING_DIR="${OUTPUT_SUB_PATH}/dashboard-kaptain-api-schema-download/${SCHEMA_VERSION}"
mkdir -p "${STAGING_DIR}"

# The image has no command of its own, and create wants one named
container=$("${IMAGE_BUILD_COMMAND}" create "${SCHEMA_IMAGE}" /nothing)
remove_container() {
  "${IMAGE_BUILD_COMMAND}" rm "${container}" > /dev/null 2>&1 || true
}
trap remove_container EXIT

for expected_schema in "${EXPECTED_SCHEMAS[@]}"; do
  if ! "${IMAGE_BUILD_COMMAND}" cp "${container}:/${expected_schema}" "${STAGING_DIR}/${expected_schema}"; then
    echo "ERROR: Expected schema file not found in the image: ${expected_schema}" >&2
    exit 1
  fi
done
echo "Schema files extracted to ${STAGING_DIR}"

# A schema of another version left here would not be this version's, and
# would not be noticed. Only the four wanted may be here beside the version.
for present in "${SCHEMAS_DIR}"/spec-dashboard-kaptain-api*.json; do
  [[ -f "${present}" ]] || continue
  wanted=false
  for expected_schema in "${EXPECTED_SCHEMAS[@]}"; do
    [[ "$(basename "${present}")" == "${expected_schema}" ]] && wanted=true
  done
  if [[ "${wanted}" != "true" ]]; then
    echo "ERROR: ${present} is not a schema of version ${SCHEMA_VERSION}: remove it" >&2
    exit 1
  fi
done

for expected_schema in "${EXPECTED_SCHEMAS[@]}"; do
  cp "${STAGING_DIR}/${expected_schema}" "${SCHEMAS_DIR}/${expected_schema}"
  echo "Installed: ${expected_schema}"
done

# Enforce: committed schemas must match the release. A schema that has never
# been committed is drift too, and git diff alone says nothing of an
# untracked file.
drifted=$(git status --porcelain -- "${SCHEMAS_DIR}/")
if [[ -z "${drifted}" ]]; then
  echo "Dashboard api schemas are up to date with release ${SCHEMA_VERSION}"
elif [[ "${BUILD_MODE:-local}" == "local" ]]; then
  echo "WARNING: Schema drift detected: committed dashboard api schemas do not match release ${SCHEMA_VERSION}" >&2
  echo "${drifted}"
else
  echo "ERROR: Schema drift detected: committed dashboard api schemas do not match release ${SCHEMA_VERSION}" >&2
  echo "${drifted}"
  exit 1
fi
