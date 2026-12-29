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
# removes whatever is in src/schemas/dashboard-kaptain-api/ but the version
# file, and copies them in. So to move to another version, change the version
# file and run this. The files already have the version in their names, so
# they are copied as they are. The image is never run: its files are taken
# from a container that is made and never started.
#
# Verifies with git that the schemas added match the release exactly, and
# fails if they do not, on this machine and on a build server alike. Added
# is enough, committed or not. A build server adds nothing, so there any
# difference fails.
#
# This is the agent's copy of how buildon-github-actions gets the schemas it
# is written to. The agent writes only the report. The version here says
# which shape of report it writes, and moves together with
# src/rust/src/report.rs.
#
# Inputs (environment variables):
#   IMAGE_BUILD_COMMAND - podman or docker (default: podman)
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

# Remove everything here but the version file, so that once the schemas are
# copied in, only this version's are left
for present in "${SCHEMAS_DIR}"/*; do
  [[ -f "${present}" ]] || continue
  [[ "${present}" == "${VERSION_FILE}" ]] && continue
  rm -f "${present}"
  echo "Removed: $(basename "${present}")"
done

for expected_schema in "${EXPECTED_SCHEMAS[@]}"; do
  cp "${STAGING_DIR}/${expected_schema}" "${SCHEMAS_DIR}/${expected_schema}"
  echo "Installed: ${expected_schema}"
done

# Enforce: what git has added here must be the release exactly. The second
# column of git's short status is what differs between the folder and what
# is added: a file changed, removed or new, and not added. Anything there
# fails. What is added and not yet committed passes, so a move to a new
# version passes once its files are added, with a warning to commit them.
not_added=$(git status --porcelain -- "${SCHEMAS_DIR}/" | awk 'substr($0, 2, 1) != " "')
if [[ -n "${not_added}" ]]; then
  echo "ERROR: Schema drift detected: the dashboard api schemas git has added do not match release ${SCHEMA_VERSION}" >&2
  echo "${not_added}" >&2
  echo "If this is a move to version ${SCHEMA_VERSION}, add these with git and run again" >&2
  exit 1
fi
staged=$(git diff --cached --name-status --no-renames -- "${SCHEMAS_DIR}/")
if [[ -n "${staged}" ]]; then
  echo "WARNING: The schemas for release ${SCHEMA_VERSION} are in place and staged, but not committed. Commit them before you push." >&2
  echo "${staged}" >&2
else
  echo "Dashboard api schemas are up to date with release ${SCHEMA_VERSION}"
fi
