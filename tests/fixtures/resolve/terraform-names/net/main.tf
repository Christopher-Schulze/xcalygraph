variable "cidr" {}
resource "a_b" "first" {
  x = var.cidr
}
output "id" {
  value = a_b.first.id
}
output "bad" {
  value = a_b.second.id
}
