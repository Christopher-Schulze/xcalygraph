local "stamp" {
  expression = timestamp()
}
source "docker" "base" {
  image = local.stamp
}
build {
  sources = ["source.docker.base"]
}
