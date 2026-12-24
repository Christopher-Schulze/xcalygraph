variable "one" { default = 1 }
variable "name" {
  type        = object({ a_b = string })
  description = "Used by a_b.first and var.region"
}
variable "region" {}
variable "comment" { # trailing comment
  default = "x"
}

locals {
  tags = {
    Name = var.name
    Nest = local.short
  }
      deep = var.region
  short = "#${var.name}"
  text  = <<-EOT
    resource { ${var.region} $${var.comment}
    a_b.first
  EOT
  after = var.region
}

// a_b.first is only mentioned
/*
resource "a_b" "ghost" {
  x = var.region
}
*/
resource "a_b" "first" {
  count    = var.region != "" ? 1 : 0
  provider = aws.west
  url      = "https://x/${var.name}" // var.comment
  label    = "a_b.second"
  dynamic "a_c" {
    for_each = local.tags
    content { v = a_c.item }
  }
  dynamic "resource" {
    for_each = local.tags
    content { v = resource.value.name }
  }
  lifecycle {
    ignore_changes = [a_c.item, label]
  }
}
resource "a_b" "second" {
  x = resource.a_c.item.id
}
resource "a_c" "item" {
  x = [for a_b in local.tags : a_b.first]
}

provider "aws" {
  alias  = "west"
  region = var.region
}

module "net" {
  source    = "./net" # local
  for_each  = local.tags
  cidr      = var.region
  providers = { aws = aws.west }
}
output "every" {
  value = [for k, v in local.tags : module.net[k].id]
}
moved {
  from = a_b.old
  to   = a_b.first
}
