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
