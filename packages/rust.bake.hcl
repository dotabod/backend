# Read after docker-compose.yml for a service that scripts/deploy/runtimes.json sets to "rust".
# The targets keep their names, so tags, labels and the release manifest work the same.
target "dota" {
  dockerfile = "packages/Dockerfile.rust"
  args       = { SERVICE = "dota" }
}

target "steam" {
  dockerfile = "packages/Dockerfile.rust"
  args       = { SERVICE = "steam" }
}

target "twitch-chat" {
  dockerfile = "packages/Dockerfile.rust"
  args       = { SERVICE = "twitch-chat" }
}

target "twitch-events" {
  dockerfile = "packages/Dockerfile.rust"
  args       = { SERVICE = "twitch-events" }
}
