#!/usr/bin/env bats
load helper

local_check() {
  fixture "local"
}

@test "runs the check" {
  fixture "x"
  run -1 local_check
  [ "$output" = local_check ]
}

@test "select implementation" {
  if [ "$mode" = first ]; then
    choose() { echo first; }
  else
    choose() { echo second; }
  fi
  caller() { choose; }
  caller
}

@test "no nested helper here" {
  choose
}
