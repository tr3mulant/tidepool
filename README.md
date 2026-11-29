# tidepool

A multi-project agent orchestrator. You chat with it, and it spins up sandboxed workers that pick up issues, open PRs, and ask you when they're stuck.

It has a Rust core, uses [Sandcastle](https://github.com/tr3mulant/sandcastle-factory) workers, runs Docker sandboxes locally or remotely, and takes pluggable LLM backends and skill packs.

> Status: planning. See the research in [sandcastle-factory#13](https://github.com/tr3mulant/sandcastle-factory/pull/13).

## License

[MIT](LICENSE)
