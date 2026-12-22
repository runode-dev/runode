---
title: PR {{input}}
auto: true
worktree: true
---
Get pull request {{input}} ready to merge, without stopping to ask.

1. Check it out with `gh pr checkout {{input}}`.
2. Read the review comments (`gh pr view {{input}} --comments`, and `gh api repos/{owner}/{repo}/pulls/<number>/comments` for the ones on lines), the failing checks (`gh pr checks {{input}}`, then `gh run view <run id> --log-failed`), and whether it conflicts with its base branch (`gh pr view {{input}} --json mergeable`; ask again while it says UNKNOWN).
3. Address every review comment, fix every failing check and resolve any conflict with the base branch. Leave two kinds of failure alone, and name them when you finish: one that also happens on the latest commit of the default branch, which this pull request did not cause, and one with a cause outside the code, such as a missing approval or secret or a service that is down. Run the tests and linters until the rest pass.
4. Commit, push to the pull request's branch, and reply to each review comment you addressed.
5. Wait for the pull request's checks: look at `gh pr checks {{input}}` every couple of minutes, not with `--watch`, which does not return while a check waits for someone. If any fail, other than the two kinds in step 3, find out why, fix it, push to the same branch and wait again, until the rest pass. A check that only waits for someone counts as the second kind. If no checks are reported, look again after a minute; if there are still none, the repository runs no checks for pull requests, so go on.
6. Finish by summing up what you changed.

Write the commit message and your replies the way a teammate who knows the code would, not like an AI assistant: plain, specific sentences in the language the project already writes in; no greetings, thanks, praise or offers to help further; no filler such as "it's worth noting" or "overall"; no headings, bold labels or bullet lists where a few sentences will do; no emoji.
