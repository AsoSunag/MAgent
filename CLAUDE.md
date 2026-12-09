# Notes for Claude

## Pull request reviews

- Review comments from `claude[bot]` (the Claude Code Review workflow) are handled by the
  reviewer agent (`.github/workflows/reviewer-agent.yml`). It checks each finding and either
  answers it or posts a fix proposal that a person applies with `/agent apply P<n>`.
- A Claude Code session that opened or watches a pull request does not fix `claude[bot]`
  review findings on its own: no commits for them, no replies to them. Leave them to the
  reviewer agent and the PR author.
- Comments from people and failing CI are still yours to handle as usual.
