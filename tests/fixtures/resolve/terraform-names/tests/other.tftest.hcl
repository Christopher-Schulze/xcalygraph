variables {
  region = "eu"
}
run "elsewhere" {
  module {
    source = "./other"
  }
  variables {
    cidr = "x"
  }
  assert {
    condition = output.every == run.elsewhere.every
  }
}
run "registry" {
  module {
    source = "hashicorp/consul/aws"
  }
  variables {
    region = "x"
  }
  assert {
    condition = output.every != ""
  }
}
