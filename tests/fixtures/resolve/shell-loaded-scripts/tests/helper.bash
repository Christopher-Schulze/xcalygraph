#!/usr/bin/env bash
source "${BATS_TEST_DIRNAME}/../lib/checks.bash"
_fake() { :; } #@fake
prepare() { check_file "$1"; } #@prepare
