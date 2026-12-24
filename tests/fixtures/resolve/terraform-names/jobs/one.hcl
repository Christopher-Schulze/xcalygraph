variable "image" {}
job "one" {
  task = var.image
}
