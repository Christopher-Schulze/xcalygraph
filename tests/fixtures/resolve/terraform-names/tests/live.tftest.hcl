run "plan" {
  variables {
    name = "x"
  }
  assert {
    condition     = a_b.first[0].id != "" && output.every != ""
    error_message = "x"
  }
}
run "net" {
  module {
    source = "./net"
  }
  variables {
    cidr = run.plan.every
  }
}
