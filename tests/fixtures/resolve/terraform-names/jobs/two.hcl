variable "image" {}
job "two" {
  task = var.image
}
