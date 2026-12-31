#!/usr/bin/env bats
load helper
@test "prepares" {
  prepare app.sh # = prepare
  _fake # = fake
}
@test "has a helper of its own" {
  only_here() { :; }
  only_here
}
@test "sees no helper of another test" {
  only_here # = 
}
