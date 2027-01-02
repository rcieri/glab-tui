# CLI Command Mapping

Every interaction with GitLab/GitHub goes through `glab` or `gh` CLI. This file documents every command used, organized by backend and operation.

## GlabBackend (`src/backend/glab.rs`)

### Data Fetching — Native Subcommands

| Operation | Command | Pagination |
|---|---|---|
| List issues | `glab issue list --output json -R <repo> [--all] --page N --per-page <api_per_page>` (`--all` unless only open issues are requested) | Loops up to `page_size/api_per_page` pages |
| Get single issue | `glab issue view <iid> --output json -R <repo>` | N/A |
| List MRs | `glab mr list --output json -R <repo> [--all] --page N --per-page <api_per_page>` (`--all` unless only open MRs are requested) | Loops up to `page_size/api_per_page` pages |
| Get single MR | `glab mr view <iid> --output json -R <repo>` | N/A |
| Get MR diff | `glab mr diff <iid> -R <repo>` | N/A |
| MR diff since the last review | In the clone: `git fetch --no-tags --refmap= origin <reviewed_sha> refs/merge-requests/<iid>/head` (skipped when both commits are local), `git diff <reviewed_sha> <head_sha>`, then the whole MR diff at the same head, which holds the only lines a comment can anchor on: `git fetch … origin <base_commit_sha> refs/merge-requests/<iid>/head` when missing and `git diff <base_commit_sha>...<head_sha>` (the newest version's `base_commit_sha`, from the versions read below) | N/A |
| List MR notes | `glab mr note list <iid> --output json -R <repo>` (prints discussions `{id, notes: [...]}`, which `parse_mr_discussions` flattens into notes tagged with their discussion id) | glab fetches every page itself |
| Current branch's pipeline (Jobs tab) | `glab ci list --output json -R <repo> --ref <branch> --per-page 1` and `glab mr list --output json -R <repo> --source-branch <branch> --per-page 1`, then `glab ci list … --ref refs/merge-requests/<iid>/head --per-page 1` when the branch has an open MR. Newest id wins | Single targeted calls, never a full MR or pipeline listing |
| List runners | `glab runner list --output json -R <repo> --per-page <N>` | Single call (then one GraphQL query fills tags, version, last contact and IP — see Runner details below) |
| List releases | `glab release list --output json -R <repo> --per-page <N>` | Single call |
| List milestones | `glab milestone list --output json --project <repo> --per-page <N>` | Single call (`milestone list` requires `--project`/`--group`, not `-R`) |
| List milestone issues | `glab issue list --milestone <title> --all --output json -R <repo> --per-page <N>` | Single call (`--milestone` filters by milestone **title**, not iid — resolved from the selected milestone at the call site) |
| List todos | `glab todo list --output=json` | Single call (done todos are added from the raw API only while the Todos tab shows read items) |
| List labels | `glab label list --output json -R <repo> --per-page <api_per_page>` | Single call (label colors feed the Labels column) |
| Merge settings (merge dialog) | `glab repo view --output json -- <repo>` (reads `merge_method` and `squash_option`) | Single call per project, once per session |
| List variables | `glab variable list --output json --jq 'map(del(.value))' -R <repo>\|--group <group> --per-page 100 --page <P>` (the `--jq` drops every value, so none reaches the Terminal tab or the cache) | Every page, whatever `page_size` is, since a cut list could hide that a group key is held by several environment scopes. A subcommand because `glab api` has no `--jq` to drop the values |

### Mutations — Native Subcommands

| Operation | Command |
|---|---|
| Create release | `glab release create <tag> -R <repo> -n <name> -N <notes>` |
| Update release | `glab release create <tag> -R <repo> -n <name> -N <desc>` (updates the existing release, since `glab release` has no `update` subcommand) |
| Delete release | `glab release delete <tag> -R <repo> -y` |
| Close/reopen milestone | `glab milestone edit <id> -R <repo> --state close\|activate` (`edit` and `delete` take the milestone's `id`, not its `iid`). A group milestone (`group_id` set, listed in group scope) takes `--group <group>` instead of `-R <repo>` here, in update and in delete: glab rejects a group path given to `-R` |
| Update milestone | `glab milestone edit <id> -R <repo>\|--group <group> --title ... --description ...`, then, when the description was erased, `glab api -X PUT projects\|groups/<path>/milestones/<id>` with `{"description": ""}` (glab never gets an empty `--description`) |
| Delete milestone | `glab milestone delete <id> -R <repo>\|--group <group>` |
| Cancel pipeline | `glab ci cancel pipeline <id> -R <repo>` |
| Retry job | `glab ci retry <job_id> -R <repo>` |
| Retry failed jobs (`R`) | `glab ci retry <job_id> -R <repo>` for each job the failed-jobs listing below returns, paced with `pace_bulk_operation()` |
| Cancel job | `glab ci cancel job <id> -R <repo>` |
| Roll back deployment | `glab ci retry <deployment job id> -R <repo>` (re-runs the selected deployment's `deployable` job) |
| Run pipeline (variables/inputs) | `glab ci run [--branch <ref>] [--mr] [--variables k:v ...] [--input k:v ...]` |
| Mark todo done | `glab todo done <id>` |
| Mark all todos done | `glab todo done --all` |
| Unsubscribe from a todo's issue/MR | `glab issue\|mr unsubscribe <iid> -R <project>` |
| Revoke MR approval | `glab mr revoke <iid> -R <repo>` |
| Rebase MR | `glab mr rebase <iid> -R <repo>` |
| MR diff refs (review anchors, MR worktree head) | `glab mr view <iid> --output json -R <repo>` (`diff_refs`) |
| Review summary note | `glab mr note create <iid> -R <repo> -m <body>` |
| Reply to review thread | `glab mr note create <iid> -R <repo> --reply <discussion-id> -m <body>` |
| Resolve/reopen review thread | `glab mr note resolve\|reopen <iid> <discussion-id> -R <repo>` |
| Create variable | `glab variable set <key> -R <repo>\|--group <group> [--scope <env>] [--masked] [--protected] [--raw] [--type file] [--description <d>]`, the value on stdin through `CliRunner::run_secret` (`--raw` when Expand is off). A subcommand because the bare value on stdin is what `run_secret` redacts from stderr, which a JSON request body would not allow |
| Update variable | `glab variable update <key> …` with the same flags and stdin. `--scope` only for a project variable: `update` takes none for a group variable and keeps the scope it finds |

### Data Fetching — Raw API

| Operation | Endpoint | Why raw API |
|---|---|---|
| List pipelines | `GET /projects/{}/pipelines?per_page=<api_per_page>&page=<P>`, up to `page_size/api_per_page` pages | None recorded: `glab ci list --output json` prints the same fields and takes `--page` / `--per-page` |
| List pipeline jobs | `GET /projects/{}/pipelines/{}/jobs?per_page=<N>` (reads `failure_reason` and `commit`) | `glab ci view` is interactive TUI; `glab ci get` returns nested pipeline object with different structure |
| Watched pipeline status | `GET /projects/{}/pipelines/{}` (reads `status`), one call per poll | None recorded: `glab ci get` also lists the pipeline's jobs, a second request per poll |
| List a pipeline's failed jobs (`R`) | `GET /projects/{}/pipelines/{}/jobs?scope[]=failed&per_page=100&page=<P>` | Same as above. Returns the latest attempt of each failed job. Pages are read until a short one, all before the first retry, since a retried job leaves the listing |
| Get job trace | `GET /projects/{}/jobs/{}/trace` (read up to `JOB_TRACE_MAX_BYTES`) | `glab ci trace` is interactive/streaming; we need programmatic text output |
| Follow job trace (follow mode poll) | `GET /projects/{}/jobs/{}/trace?byte_offset=<N>&byte_limit=<≤500 KiB>` | Only the bytes after what is shown; a server that ignores the parameters is detected and polled with full (bounded) reads |
| List done todos | `GET todos?state=done` | `glab todo list` only shows pending |
| List branches | `GET /projects/{}/repository/branches?per_page=<N>` | No `glab branch` command |
| Create branch | `POST /projects/{}/repository/branches?branch=...&ref=...` | No `glab branch` command |
| Delete branch | `DELETE /projects/{}/repository/branches/{}` | No `glab branch` command |
| List environments | `GET /projects/{}/environments?per_page=<N>` | No native command |
| Project activity feed | `GET /projects/{}/events?after=<date>&per_page=100&page=<P>` (≤10 pages) | `glab user events` only lists the signed-in user; `domain::contributions::parse_gitlab_events` filters locally |
| List deployments | `GET /projects/{}/deployments?per_page=<N>&order_by=id&sort=desc[&environment=<name>]` | No native command. The API sorts oldest first by default, which would cut the newest deployments off the page |
| Environments' last deployment | `GET /projects/{}/deployments?per_page=<N, at most 100>&order_by=id&sort=desc`, run by `list_environments`; each environment takes its newest deployment of any status from that page | The environment list carries no `last_deployment` (only the single-environment GET does). An environment without a deployment in that page, or every one when the call fails, shows none |
| Stop environment | `POST /projects/{}/environments/{}/stop` | No native command |
| List members | `GET /projects/{}/members/all?per_page=100` | `glab repo members` only has add/remove |
| Runner details (tags, version, last contact, IP) | `glab api graphql` over `project(fullPath:).runners { id tagList contactedAt managers { version ipAddress contactedAt } }`, one query after `glab runner list` | `glab runner list` returns none of these fields and `glab runner` has no view subcommand. GitLab deprecated the runner's own `version` and stopped returning its `ip_address` in 17.0 in favour of the runner managers. A runner the query does not return (a group or project runner the token cannot read) still lists, with those fields unknown |
| Retry pipeline | `POST /projects/{}/pipelines/{}/retry` | `glab ci retry` is job-only; no pipeline retry subcommand |
| Start manual job | `POST /projects/{}/jobs/{}/play` | None recorded: `glab ci trigger <job-id>` plays that job directly |
| Pipeline duration and user (repository scope) | `glab api graphql` over `project(fullPath:) { p0: pipelines(ids: [...]) { nodes { id duration user { username name } } } … }`, after the pipeline list pages: up to 5 aliases of at most 20 global ids each, so one query covers 100 pipelines, batched past that | `GET /projects/{}/pipelines` returns `PipelineBasicWithMetadata`, which has neither field, and `glab ci list` prints the same list. GitLab refuses more than 20 ids per `pipelines(ids:)`. A failed query leaves its pipelines' Duration and Actor unknown |
| MR approval/mergeability state and head pipeline | `glab api graphql` over `mergeRequests(iids: [...])`, reading `headPipeline { id status ref updatedAt }` beside the approval and merge fields | `glab mr list` exposes neither axis, and the MR list (`MergeRequestBasic`, in both scopes) has no `head_pipeline`; one bulk query fills the Approval/Mergeable/Pipeline columns (batches of `MR_STATE_QUERY_BATCH_SIZE`, 100 iids) |
| List group issues | `GET /groups/{}/issues?state=...&per_page=<N>&page=<P>` | `glab issue list -g` spans each project via separate requests; a single group endpoint aggregates across the whole group. Group path is `%2F` URL-encoded. |
| List group MRs | `GET /groups/{}/merge_requests?state=...&per_page=<N>&page=<P>` | Same rationale as group issues |
| List group milestones | `GET /groups/{}/milestones?per_page=<N>` | Native `glab milestone list --group` returns only the group's own milestones per project |
| List group labels | `GET /groups/{}/labels?per_page=<N>` | `glab label list -g` has no pagination control |
| Review draft notes | `POST /projects/{}/merge_requests/{}/draft_notes` per comment, then one `POST .../draft_notes/bulk_publish`. When a later draft note or `bulk_publish` fails, `DELETE .../draft_notes/{id}` for each note the attempt created, so a retry does not publish them twice | `glab mr note create` posts one note at a time and cannot batch them into a review |
| Read a variable's value (Variables edit overlay) | `GET /projects/{}/variables/{key}?filter[environment_scope]=<env or *>` or `GET /groups/{}/variables/{key}`, through `CliRunner::run_secret`, which logs the call without its reply | None: `glab variable get` wraps the same endpoint. The project filter is always sent, since an unfiltered request fails once the key exists in two scopes. The group endpoint takes no environment filter |
| Delete variable | `DELETE /projects/{}/variables/{key}?filter[environment_scope]=<env or *>` or `DELETE /groups/{}/variables/{key}` | None: `glab variable delete` wraps the same endpoint |
| MR diff versions | `GET /projects/{}/merge_requests/{}/versions?per_page=100`, `api graphql` `currentUser` | No native command |

## GhBackend (`src/backend/gh.rs`)

### Data Fetching — Native Subcommands

| Operation | Command | Pagination |
|---|---|---|
| List issues | `gh issue list --json number,title,state,... -R <repo> --state <s> --limit <N>` | Single `--limit` call (N = page_size × 10). `<s>` is `open` / `closed` when the State filter selects exactly that state, otherwise `all` |
| Get single issue | `gh issue view <iid> --json ... -R <repo>` | N/A |
| List PRs | `gh pr list --json number,title,state,... -R <repo> --state <s> --limit <N>` | Single `--limit` call. `<s>` is `open` / `merged` / `closed` when the State filter selects exactly that state, otherwise `all`. `closed` also returns merged PRs, which the State filter hides. No review or merge fields: see PR review and merge state |
| Get single PR | `gh pr view <iid> --json ... -R <repo>` | N/A |
| Get PR diff | `gh pr diff <iid> -R <repo>` | N/A |
| Get PR diff over 20,000 lines (only after `gh pr diff` fails with `too_large`) | `gh pr view <iid> -R <repo> --json baseRefOid,headRefOid`, then in the local clone: `git fetch --no-tags --refmap= origin <baseRefOid> pull/<iid>/head` (skipped when both commits are local) and `git diff <baseRefOid>...<headRefOid>` | N/A |
| PR diff since the last review | `gh pr view <iid> -R <repo> --json reviews,headRefOid,baseRefOid`, then in the clone `git fetch --no-tags --refmap= origin <reviewed_sha> pull/<iid>/head` (skipped when both commits are local), `git diff <reviewed_sha> <head_sha>`, then the whole PR diff at the same head, which holds the only lines a comment can anchor on: `git fetch … origin <baseRefOid> pull/<iid>/head` when missing and `git diff <baseRefOid>...<headRefOid>` | N/A |
| Check out MR/PR worktree | `gh api /repos/<repo>/pulls/<iid>` (`head.sha`; GitLab: `diff_refs`), then `git fetch --no-tags --refmap= <remote> pull/<iid>/head` (`refs/merge-requests/<iid>/head`) when missing, where `<remote>` is the checkout's remote whose URL names `<repo>`, else `origin`, and `git worktree add --detach`, or for an existing path `git worktree list --porcelain` (it must be a worktree of the checkout) and `git -C <worktree> switch --detach --no-overwrite-ignore` | N/A |
| PR conversation comments and review summaries (review threads) | `gh pr view <iid> -R <repo> --json comments,reviews`, run beside the review-comment and `reviewThreads` calls | gh fetches every page itself |
| Current branch's run (Jobs tab) | `gh run list -R <repo> --branch <branch> --limit 1 --json databaseId` | Single call. PR runs carry the head branch |
| List pipeline jobs | `gh run view <id> --json jobs --jq .jobs -R <repo>` (each job's `steps` name its failed step) | Single call |
| Get job trace | `gh run view --job <id> --log -R <repo>` | N/A |
| List milestone issues | `gh issue list --milestone <id> --state all --json ... -R <repo> --limit <N>` | Single call |
| List labels | `gh label list --json name,color -R <repo> --limit 100` | Single call (label colors feed the Labels column) |
| Merge settings (merge dialog) | `gh repo view --json mergeCommitAllowed,squashMergeAllowed,rebaseMergeAllowed,viewerDefaultMergeMethod -- <repo>` | Single call per repository, once per session |
| Notification body of an issue or PR without comments (Todos preview) | `gh issue view <n> -R <repo> --json body,author` / `gh pr view <n> -R <repo> --json body,author` | N/A (on demand, for the notification resting in the preview) |

### Mutations — Native Subcommands

| Operation | Command |
|---|---|
| Retry run | `gh run rerun <id> -R <repo>` |
| Retry failed jobs (`R`) | `gh run rerun <id> --failed -R <repo>` |
| Cancel run | `gh run cancel <id> -R <repo>` |
| Cancel job | not supported — GitHub cancels only whole runs, so the Jobs tab's `cancel` key is GitLab only |
| Retry job | `gh run rerun --job <id> -R <repo>` |
| Create release | `gh release create <tag> -R <repo> -t <name> -n <notes>` |
| Update release | `gh release edit <tag> -R <repo> -t <name> -n <desc>` |
| Delete release | `gh release delete <tag> -R <repo> -y` |
| Rebase PR | `gh pr update-branch <iid> -R <repo> --rebase` |
| Resolve review thread | not supported — `Backend::set_thread_resolved` errors on GitHub |
| Create/update variable or secret | `gh variable\|secret set <name> -R <repo> [--env <env>]` or `--org <org> [--visibility <v>]`, the value on stdin through `CliRunner::run_secret`. Setting an existing name replaces its value, so a create first lists the variables or secrets of that place (the list call below) and fails when the name is taken. A subcommand because `gh secret set` encrypts the value with the public key of the repository, environment or organization, and `gh variable set` creates or updates in one call and resolves the repository id an environment variable needs |

### Data Fetching — Raw API

| Operation | Endpoint | Why raw API |
|---|---|---|
| List PR review comments | `gh api --paginate /repos/{}/pulls/{}/comments?per_page=100`, plus `gh api graphql --paginate` over `reviewThreads(first:100, after:$endCursor) { pageInfo nodes { isResolved comments(first:1) } }` for the resolution state | `gh pr view --json comments` lacks inline line/position fields needed for diff review, and REST comments carry no resolution state. Every page is read: `page_size` does not bound them. A reply takes its thread's state through `in_reply_to_id`, which always names the thread's first comment |
| Get current user login | `gh api user --jq .login` | Needed to derive "your" workflow/approval state for the MR/PR review columns |
| List viewed files | `gh api graphql --paginate` over `pullRequest.files(first:100, after:$endCursor) { path viewerViewedState }` | REST and `gh pr` expose no per-user "Viewed" state |
| Mark / unmark files viewed | `gh api graphql` aliased `markFileAsViewed` / `unmarkFileAsViewed` mutations (≤ 50 per request) | No REST or native equivalent |
| PR review, merge and check state (Approval/Mergeable/Workflow/Action) | `gh api graphql`, one aliased `pullRequest(number: N) { reviewDecision mergeable mergeStateStatus latestOpinionatedReviews latestReviews commits(last: 1) { nodes { commit { statusCheckRollup { state } } } } }` per PR, ≤ 50 per query | With these fields `gh pr list` times out (502/504) |
| PR stack positions (Stack column) | `gh api graphql` with one aliased `pullRequest(number: N) { stack stackEntry }` per listed PR | `gh pr list --json` has no stack fields. Runs once per PR-list fetch, only while `App::is_stack_column_needed()` (Stack column shown or grouped by), via `spawn_fetch_pr_stack_summaries` after `MrsFetched` |
| One PR's stack | `gh api graphql` over `pullRequest(number:N) { stackEntry stack { entries(first:50) } }` | No native command. On demand only: the inspector (`dispatch_inspected_pr_stack_fetch`, debounced), `Y` (`view_stack`) and `m` (`merge_mr`), the last two through `with_pr_stack` in `handlers/tabs.rs`, which waits on `App::pending_stack_action`. Results live in `App::pr_stacks` for the session and are re-applied after every list refresh by `App::apply_pr_stacks` |
| Merge a stacked PR (`Backend::merge_pr_stack`) | `PUT /repos/{}/pulls/{}/merge-async` with `merge_method`, then `GET .../merge-async/{uuid}` every 2 s while `pending` | `gh pr merge` calls the GraphQL `mergePullRequest` mutation, which refuses stacked PRs. Merges the PR with every open PR below it, all or nothing (a merge-queue base enqueues them). Single merges of a stacked PR open `ConfirmAction::MergeStack`. Bulk merges look the selection up with `list_pr_stack_summaries` and route stacked PRs here |
| List actions/runs | `GET repos/{}/actions/runs?per_page=<min(N, 100)>&page=<P>`, until N runs or a short page | `gh run list --json` has no actor, repository or head commit (Actor column, project path, triggering commit) |
| Watched run status | `GET repos/{}/actions/runs/{}` (reads `status` and `conclusion`), one call per poll | None recorded: `gh run view --json status,conclusion` reads the same run |
| List releases | `GET repos/{}/releases?per_page=<N>` | `gh release list --json` has no body or author (the release preview's description and author) |
| List runners | `GET /repos/{}/actions/runners?per_page=<N>` (labels become the runner's tags) | No native command |
| List milestones | `GET /repos/{}/milestones?state=all&per_page=<N>` | No `gh milestone` command |
| List notifications | `GET notifications[?all=true]` | No `gh notification` command |
| Mark notification read | `PATCH notifications/threads/{}` | No native command |
| Mark notification done | `DELETE notifications/threads/{}` | No native command |
| Mark all notifications read | `PUT notifications` | No native command |
| Unsubscribe from notification thread | `DELETE notifications/threads/{}/subscription` | No native command |
| Notification comment / body (Todos preview) | `GET repos/{}/issues/comments/{}` (the notification's `latest_comment_url`), else a subject other than an issue or PR (release, discussion, commit) | A comment and those subjects have no native command. An issue or PR subject goes through `gh issue view` / `gh pr view` instead. On demand only, for the notification resting in the preview |
| List branches | `GET /repos/{}/branches?per_page=<N>` | No native command |
| Create branch | `POST /repos/{}/git/refs` | No native command |
| Delete branch | `DELETE /repos/{}/git/refs/heads/{}` | No native command |
| List environments | `GET /repos/{}/environments?per_page=<N>` | No native command |
| Repository activity feed | `GET /repos/{}/events?per_page=100&page=<P>` (≤3 pages) | No native command; `domain::contributions::parse_github_events` filters locally |
| List deployments | `GET /repos/{}/deployments?per_page=<N>[&environment=<name>]` | No native command |
| Deployment statuses (Deployments `Status` column) | `gh api graphql` over `repository.deployments([environments:], first:<N ≤ 100>, orderBy: CREATED_AT DESC) { nodes { databaseId latestStatus { state } } }`, right after the deployment list, matched to it by `databaseId` (the REST id) | The REST deployment list has no status, and one query replaces a `statuses` call per deployment. A failed query leaves the statuses empty without a toast |
| Stop environment | `GET /repos/{}/deployments?per_page=30&environment=<name>`, then `GET /repos/{}/deployments/{}/statuses?per_page=1` for each, newest first, until one is `success`, then `POST /repos/{}/deployments/{}/statuses` with `state: inactive` on that one | GitHub has no environment stop: deactivating the live deployment (the newest whose latest status is `success`) is its equivalent. The deployment list carries no status, so each one is asked |
| Roll back deployment | `POST /repos/{}/deployments` with `ref: <sha>`, `environment`, `auto_merge: false`, `required_contexts: []` | No native command. Empty `required_contexts` skips GitHub's commit-status check, which would refuse an already deployed SHA whose statuses are not all green |
| List members | `GET /repos/{}/assignees?per_page=100` | No native command |
| Update milestone | `PATCH repos/{}/milestones/{}` | No `gh milestone` command |
| Close/reopen milestone | `PATCH repos/{}/milestones/{}` with `state=closed\|open` | No `gh milestone` command |
| Delete milestone | `DELETE repos/{}/milestones/{}` | No `gh milestone` command |
| Submit review | `POST /repos/{}/pulls/{}/reviews` (`body`, `event`, `comments[]` with `side`/`start_line`) | `gh pr review` has no inline comments; one call carries the whole review |
| Reply to review thread | `POST /repos/{}/pulls/{}/comments` with `in_reply_to` | `gh pr comment` cannot reply to a review comment |
| List variables and secrets | `gh api --paginate --jq '.variables[] \| {name, updated_at}' repos/{}/actions/variables?per_page=100`, the same for `secrets`, then both for each environment that `gh api --paginate --jq '.environments[].name' repos/{}/environments?per_page=100` names (`repos/{}/environments/{}/variables\|secrets`), all run concurrently. At org scope `orgs/{}/actions/variables\|secrets` with `visibility` kept too. A place that fails is named in an error while the others' rows are shown | None: `gh variable list` / `gh secret list` wrap the same endpoints. The `--jq` drops each variable's `value` |
| Read a variable's value (Variables edit overlay) | `GET repos/{}/actions/variables/{name}`, `repos/{}/environments/{}/variables/{name}` or `orgs/{}/actions/variables/{name}`, through `CliRunner::run_secret`, which logs the call without its reply. Never for a secret, which GitHub does not return | None: `gh variable get` wraps the same endpoints |
| Delete variable or secret | `DELETE` on the variable's or secret's path above | None: `gh variable delete` / `gh secret delete` wrap the same endpoints |

## User-Triggered Mutations

Key handlers in [src/handlers/](../src/handlers/) (`tabs.rs`, `overlays/`, `diff_view.rs`, `editor_result.rs`) run these through `GitlabClient`, which forwards to the matching `Backend` method (`close_issue`, `merge_mr`, `toggle_mr_draft`, `create_release`, `edit_comment`, `delete_comment`, `open_in_browser`, …) in `glab.rs` / `gh.rs`. No handler runs `gh` or `glab` itself, and the edit menu's branch and tag selectors read the checkout through `RepoOps::list_local_branches` / `list_local_tags`. "Edit Comment" and "Delete Comment" in the diff view's comment actions call `ReviewOps::edit_comment` / `delete_comment`, which go through `CliRunner::raw_api`: `gh api -X PATCH|DELETE repos/{}/pulls/comments/{}` (or `issues/comments/{}` for a conversation comment) / `glab api -X PUT|DELETE projects/{}/merge_requests/{}/notes/{}`, with the new body written to stdin through `--input -`.

| Action | Command |
|---|---|
| Create issue | `gh issue create -R <repo> --title <t>` (plus `--body`, `--label`, `--assignee`, `--milestone` when set; the GitHub create form has no due date or weight) / `glab issue create -y --title <t>` |
| Edit issue/MR | `gh issue edit` / `gh pr edit` / `glab issue update` / `glab mr update` (with field flags; people as `--add-assignee` / `--remove-assignee`, `--add-reviewer` / `--remove-reviewer` on GitHub, `--assignee=+user` / `--assignee=!user`, `--reviewer=+user` / `--reviewer=!user` on GitLab) |
| Close issue/MR | `gh issue\|pr close <iid>` / `glab issue\|mr close <iid>` |
| Reopen issue/MR | `gh issue\|pr reopen <iid>` / `glab issue\|mr reopen <iid>` |
| Delete issue (Glab) | `glab issue delete <iid> -R <repo>` |
| Delete MR (Glab) | `glab mr delete <iid> -R <repo>` |
| Delete issue (GH) | `gh issue delete <iid> -R <repo> --yes` |
| Approve MR | `gh pr review <iid> --approve` / `glab mr approve <iid>` |
| Merge MR | `gh pr merge <iid> -R <repo> --merge\|--squash\|--rebase [--delete-branch] [--auto]` / `glab mr merge <iid> -R <repo> [--squash\|--rebase] [--remove-source-branch] [--auto-merge=true] [--sha=<sha>] --yes` (the `--yes` flag skips the CLI's interactive confirmation; multiple selected MRs are merged in sequence through `Backend::merge_mr`). A GitLab merge other than Squash, on a project that does not squash every merge, first reads the MR's own squash flag (`glab mr view <iid> --output json -R <repo>`) and, when it is set, clears it with `glab mr update <iid> --squash-before-merge -R <repo>`: GitLab follows that flag whatever `glab mr merge` is asked, and `--squash-before-merge` flips the flag rather than setting it. When the merge then fails, the same call sets the flag again |
| Toggle draft (→ ready) | `gh pr ready <iid>` / `glab mr update <iid> --ready` |
| Toggle draft (→ draft) | `gh pr ready <iid> --undo` / `glab mr update <iid> --draft` |
| Create milestone | `gh api repos/{}/milestones -f title=...` (POST, since fields are given) / `glab api -X POST --input - projects/{}/milestones` (JSON body: `title`, plus `description`, `start_date`, `due_date` when set) |
| Create branch | `glab api POST ...repository/branches` / `gh api POST ...git/refs` |
| Delete branch | `glab api DELETE ...repository/branches/{}` / `gh api DELETE ...git/refs/heads/{}` |
| Run pipeline | `gh workflow run` / `glab ci run [--mr]` |
| Create/edit/delete variable or secret | `glab variable set\|update` / `gh variable\|secret set`, value on stdin, and the API deletes (see the backend sections) |
| Open in browser | `gh issue\|pr\|run view --web` / `glab issue\|mr view -w`. GitLab pipelines open by URL through `git web--browse`, since `glab ci view` refuses to run without a terminal, even with `-w` |

> `glab ci run` notes: variables/inputs are passed via the plural `--variables k:v` / `--input k:v` flags (not `--variable`), and `--mr` is only passed when no variables or `workflow_dispatch` inputs are set.

## CLI Command & Flag Reference

The `glab` and `gh` subcommands and flags (`glab v1.122.0` / `gh v2.102.0`) are listed in [cli-reference.md](cli-reference.md). It shows which subcommands and flags exist and what they take. `scripts/gen-cli-reference.sh` regenerates it from the `--help` of the versions pinned at its top. The e2e harness checks every call the CLI mocks record against it (`tests/e2e/cli_contract.rs`, on `Sandbox` drop), so a call to a subcommand or flag the pinned CLI lacks fails the test that made it. So does a call to a glab command the script's probe marks `needs a terminal`, or marks `unknown` and `TERMINAL_UNKNOWN` in `cli_contract.rs` does not list. After upgrading a CLI, bump the pin and rerun the script. `.github/workflows/cli-reference.yml` runs it with `--check`, which fails when the committed file is not what the pinned CLIs generate.
