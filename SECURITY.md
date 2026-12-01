# Security

Report a vulnerability as the
[organization security policy](https://github.com/swarea/.github/blob/main/SECURITY.md)
describes. This is a single-maintainer project with no guaranteed response
time.

## What counts here

AED governs an agent session it starts. These are in scope:

- a way for the managed agent to raise its own model or effort, switch
  models, regain delegation tools, or add charge, through the session AED
  manages;
- AED reporting a configuration as confirmed when the host did not
  confirm it;
- prompts, replies, tool arguments or resource-request text reaching the
  `--events` log or a session record;
- a session record or event log created readable by other users.

## What does not

AED is not a sandbox. The agent's shell can start other processes,
including another agent CLI with the same credentials, and a session opened
with the native CLI runs ungoverned. Neither is a vulnerability in AED.
[How it works](docs/how-it-works.md#the-boundary) describes the boundary.
