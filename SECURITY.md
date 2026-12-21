# Security

Heron runs a set-up script as root, hands AI agents machines of their own, and decides which
web sites those machines may reach. A mistake in any of that matters, so reports are welcome.

## Reporting a problem

Please report it privately: on the repository's **Security** tab, choose **Report a
vulnerability**. Do not open a public issue for something that could harm other users before
it is fixed.

Say what you ran, what you expected and what happened instead. A command or a small script
that shows it is the most useful thing you can send.

Heron is a personal project kept up by one person. Expect an answer within a week or so, not
within hours. Fixes go to `main`; there are no older versions that get them.

## What counts

- A sandbox reaching this PC, the home network, another sandbox, or a site that is not on its
  list.
- An agent getting something the rules in `rules.toml` deny, or something it must ask for,
  without the question being asked.
- `setup-incus.sh` or `install.sh` changing more than they say they will.
- Text that an agent or a sandbox wrote making the window or the server run a command, or
  making a question look like something else than it is.
- A secret (a key, a token, a private path) ending up in the action log or in the output of
  `heron --json`.

## Known limits

These are known and written down, so they need no report:

- The limits under ["Limits you should know"](README.md#limits-you-should-know) in the README:
  snapshot disk space, any program of yours answering a question, and git hooks in an agent's
  own copy of a project.
- Sandboxes share the Incus bridge `incusbr0` with any Incus machines of your own, so the
  fence around sandboxes (no private addresses, no IPv6, no reaching each other) applies to
  your own machines on that bridge too. The README says so under
  ["Add sandboxes for agents"](README.md#add-sandboxes-for-agents-optional).
- The advisory for `lru` named under ["If it misbehaves"](README.md#if-it-misbehaves).
