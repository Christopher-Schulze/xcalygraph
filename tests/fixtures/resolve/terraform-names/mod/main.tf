variable "size" {}
resource "a_b" "sized" {
  size = var.size
  data = file("${path.module}/tpl.sh")
  seen = ephemeral.a_e.key.value
  loop = "%{ for local in var.size }${local.after}%{ endfor }"
}
ephemeral "a_e" "key" {}
module "far" {
  source    = "../net"
  providers = { aws.west = aws.east }
  cidr      = 10-var.size
}
