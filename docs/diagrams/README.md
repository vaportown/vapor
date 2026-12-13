# Read the Vapor architecture diagram

Follow one session from left to right. The terminal runs the client. The daemon checks which harnesses can take work, grants a lease, and consults enabled plugins. For example, a routing plugin can request a window while the host decides which pane has space.

[Light diagram](architecture-light.svg) · [Dark diagram](architecture-dark.svg) · [Trace a routing decision](../programmable-routing.md)

Both diagrams are generated from [the Vapor catalog](https://github.com/vaportown/vapor-diagrams). Use Node.js 24 or later with `vapor-diagrams` beside this checkout. From the root of `vapor`, print the diagram as a text outline to read the labels and connections in order.

```sh
node ../vapor-diagrams/src/cli.ts text vapor
```

## Regenerate

Change the catalog entry in `vapor-diagrams` when a command, label, or connection changes. Then render both SVGs in one pass. Vector icons let the README render without loading an icon font.

```sh
node ../vapor-diagrams/src/cli.ts render vapor --out docs/diagrams --name architecture --icon-mode vector
git diff --stat -- docs/diagrams
```

Open both images and follow the arrows. Compare the commands at the bottom with the [terminal guide](../../README.md) and check the action names against the [plugin reference](../extensions.md#capabilities). Rendering again with the same catalog should give the same files.
