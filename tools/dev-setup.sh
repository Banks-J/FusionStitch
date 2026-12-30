#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Prepares a fresh clone: commit checks and a neutral commit identity.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
git config core.hooksPath .githooks
git config user.name FusionStitch
git config user.email noreply@fusionstitch.invalid
echo "ready"
