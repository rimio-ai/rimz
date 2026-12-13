# Packs

`rimz packs` manages machine-wide definition and skill packs installed from Git or linked from local checkouts. It needs no running room. Global flags and output conventions are in the [CLI reference](../cli.md); definition precedence and inheritance are in [Markdown definitions](../definitions.md#definition-tiers), and skill precedence is in [configuration](../../guide/configuration.md#skills). A project declares the packs it needs under `[packs] expect` in its config, as described in [expected packs](../../guide/configuration.md#expected-packs).

```sh
rimz packs [--json]
rimz packs list [--json]
rimz packs install <SOURCE> [--yes]
rimz packs update [<PACK>] [--yes]
rimz packs show <PACK> [--json]
rimz packs remove <PACK>
rimz packs exclude <PACK>[:<NAME>] [--type <TYPE>]
rimz packs include <PACK>[:<NAME>] [--type <TYPE>]
rimz packs customize <PACK>:<NAME>... [--type <TYPE>] [--copy | --set <FIELD>=<VALUE>...]
rimz packs diff <PACK>:<NAME> [--type <TYPE>]
rimz packs reset <PACK>:<NAME> [--type <TYPE>] [--identical]
rimz packs reset <PACK> [--type <TYPE>] --identical
```

Pack names use `[A-Za-z0-9_-]+` and are unique across installed sources, so a third-party pack for one provider carries an owner prefix (`acme-claude`). Item types are `agents`, `subagents`, `teams`, `traits`, `skills`, and `workflows`. Harness bases belong to `agents`, not a separate type. Qualified `<pack>:<name>` keys select items for exclusions and definition `extends:` parents; they are not launch specs.

## Install from Git

Every source contains a [rimz-packs.toml](#manifest). These source forms are accepted:

| Source | Repository and selection |
| --- | --- |
| `crew[/<pack>][@<ref>]` | `https://github.com/rimio-ai/rimz-crew`. |
| `skills[/<pack>][@<ref>]` | `https://github.com/rimio-ai/rimz-skills`. |
| `github:<owner>/<repo>[/<pack>][@<ref>]` | A GitHub repository. |
| `<scheme>://...[@<ref>][#<pack>]`, `[user@]host:path[@<ref>][#<pack>]` | A Git URL. |
| `.`, `..`, `~`, `/path`, `./path`, `../path`, `~/path` | A linked local checkout; [linked installation](#install-or-refresh-a-linked-source) differs below. |

A source containing whitespace or control characters is invalid. A `github:` owner and repository, and a `https://github.com/` URL path, must each be two segments of letters, digits, `.`, `_`, or `-`. Trailing slashes, then one trailing `.git`, are removed for source identity: `crew`, `github:rimio-ai/rimz-crew`, and `https://github.com/rimio-ai/rimz-crew.git` are the same source. Git fetches the given URL, not that identity; shorthand expands to its HTTPS URL. Reinstalling another spelling of the same source replaces its fetch URL. In a shorthand, the first `@` starts the ref; in a URL it is the first `@` after the host part, so an authentication user is not mistaken for a ref. A ref may contain `/`. A URL path cannot take a `/<pack>` selector: in a URL the last `#` starts the pack selector, after any ref (`https://git.example.com/acme/rimz-crew@v2#acme-codex`). The text after it must be a pack name, so a ref or repository path containing `#` cannot be spelled, and the selector is not part of source identity. A shorthand refuses a `#<pack>` selector and names its `/<pack>` spelling as the fix: `crew@main#codex` suggests `crew/codex@main`. A linked path keeps `#` as an ordinary character.

A source without a selector installs its `default = true` packs, or all packs if none is marked default. A selector installs that pack. Installing more from the same source adds to its installed pack set and retains exclusions. A pack name owned by another source is refused with `rimz packs remove <pack>` as the fix.

Without `@<ref>`, a source follows the remote's default branch, official or not. An explicit ref pins the source, resolving a tag before a branch of the same name, then a full 40-hex commit ID. Reinstalling a branch pin resolves its current tip. A bare reinstall unpins the source. One source has one ref and commit: selecting another pack or changing a pin moves all its installed packs together. A reinstall whose new commit omits an installed pack refuses without changes and names `rimz packs remove <pack>` as the fix before retrying.

A pack's [`rimz` range](#manifest) gates every Git install. When the transaction would install a pack, a required one included, from a commit whose range excludes the running RimZ, nothing is installed: RimZ prints `Install held; nothing changed.`, one line per such pack as `<pack> from <source> at <commit> requires RimZ <range>, but this is RimZ <version>.`, and a line naming `rimz update`, then exits 1. An explicit `@<ref>` is held the same way, and no flag overrides the hold.

Git installs resolve `requires` transitively in the same transaction. Any installed pack of the required name satisfies a requirement, including a linked or excluded one. A requirement from an already installed source uses its installed commit without fetching when that commit ships the pack. If the pack is absent at the installed commit and the Git source is unpinned, that source moves at its following rule in the same review and commit, retaining its other packs and exclusions and staying unpinned, and the packs it then ships have their requirements resolved at the new commit. Pinned and linked sources never move for a requirement. When an installed pinned source lacks the pack, the refusal names the reinstall command, which unpins the source, or pinning a ref that ships the pack. A source the same command fetched at its own ref names no fix, since that ref ships no such pack. A new official dependency of a pinned official parent shares the parent's tag or branch name and pin, even when the parent was joined at its installed commit. A commit ID cannot carry across repositories, so its dependency follows its own unpinned rule, as do the dependencies of an unpinned parent and other new dependencies. Cycles end without duplicating packs. Removal never cascades to dependencies.

### Review and confirmation

Before activating a Git install, RimZ prints `Pack install review`, then each added or moved pack's source, ref, 8-character commit, pin, and reason (`named` or `required by <pack>`), or `No changed packs.`. A move adds a `from <old> -> <new>` line, and a source with several installed packs adds `All packs in this source share its ref and commit.`. Its items are grouped by type, with exclusions, home overrides, conflicts, and failures named. An item name, path, or message a pack supplies, and a profile name or tool list in the `Profiles` section, prints on one line: each control character, line or paragraph separator, and bidirectional control in it shows as its escape (`\n`, `\r`, `\u{1b}`). A backslash prints as itself, so a `\n` in a row is either a line break in the name or those two characters; `rimz packs show <pack> --json` carries the raw value and tells which. Every human line of `rimz packs`, its `problem:` and warning lines, and `rimz agents validate` print such values the same way. The `rimz packs exclude` command a conflict or failure names quotes its `<pack>:<name>` argument for the shell; for a name holding a control character the printed command shows the escape and does not select that item as pasted, so take the exact name from `--json`. Then a `Profiles` section lists each added or changed launchable agent, subagent, and team-seat profile once, as `<name> (<namespace>)`, including home profiles that inherit from a pack. The summary uses two complete definition loads, including staged skills, inheritance, and provider defaults. Mode comparison applies the provider's [mapping, default, and launch transport](../agent-support.md#permission-modes) to the declared request, without inspecting argv.

Each profile shows its resolved provider kind and effective mode (printing `<transport> (recorded <recorded>)` when a Yolo-group agent runs `auto-approve` with Yolo transport), isolation, tools, and allowed-tools. `[widened]` marks a higher transport or recorded mode (`plan < ask < auto < auto-approve < yolo`, so moving a Yolo-group profile from `auto-approve` to `yolo` widens the recorded mode, and moving from `auto` to `auto-approve` widens the transport on every Yolo-group kind except Pi, where `auto` already resolves to `yolo`), looser isolation (`sandbox` to `scoped` to `host`), an added tool base or `Agent` child type, or any added allowed-tools rule. A changed kind is printed but never itself marked; a mode change caused by that kind's mapping or default can still widen. The same fields can grant different capabilities under another provider (a Codex profile with `tools: [Read]` still edits the workspace through patches), so read the printed kind. An unset mode compares as the kind's mapped default (Auto for Claude, Codex and OpenCode, Yolo for Pi, which maps Ask, Auto, Plan, and Yolo to Yolo), or Ask for kinds without a default. Unset isolation compares as the machine setting, and unset tools as all tools. An empty `Agent` type list grants all types; restriction text on other tools is not a launch grant. Allowed-tools rules compare by text, so rewording a rule can mark widening. A new profile compares against the all-unset baseline with Ask mode; a removed profile never widens. Skill frontmatter allowed-tools is not parsed or compared. A run with no changed profile prints `No changed profiles.`.

The summary always prints. An unchanged install needs no confirmation and prints `Already up to date: <pack>.` for each of the source's packs. Otherwise, when stdin is a terminal, RimZ asks `Install these packs? [y/N]` on stderr, and an empty answer means no. Answering no prints `Install aborted; nothing changed.` and succeeds with nothing activated. Without a terminal, pass `--yes`; without it the summary prints, nothing installs, and the command exits 1. `--yes` skips only the question, not the summary. A committed install prints `Installed <pack>.` for each added or moved pack, with a `rimz packs show` next step. These definitions grant capabilities like home definitions; the summary is not a sandbox. See [security and trust](../../guide/security.md#what-rimz-changes-on-your-machine).

Fetching, staging, and confirmation do not hold the installation-record lock. If another pack mutation changes the record before commit, this install aborts with nothing changed and asks you to run it again. Git children are bounded to 120 seconds per command, have no terminal prompts, hooks, or inherited repository-local Git variables, and fetch only the resolved commit at depth 1, without tags or submodules. Unless `GIT_SSH_COMMAND`, `GIT_SSH`, or `core.sshCommand` is set, SSH runs with `BatchMode=yes`, so a key that needs a passphrase prompt fails.

## Update Git sources

`rimz packs update` checks installed sources in record order. Each source has its own transaction, also moving an unpinned dependency when its installed commit lacks a newly required pack. That dependency shares the review and commit; its later turn is already up to date. `update <PACK>` starts with the source containing that pack, moving all of that source's installed packs together and resolving its requirements the same way. Unpinned sources follow their remote default branch. Updates keep the installed pack selection and exclusions rather than adding newly marked defaults. If the new commit omits an installed pack, that source's update fails without changing its entry or record; the error names `rimz packs remove <pack>` as the fix before retrying.

[`rimz update`](./maintenance.md#update-rimz) also runs this step after updating RimZ.

With no installed source, `update` prints `No installed packs. Install crew with: rimz packs install crew` and succeeds. An unknown `<PACK>` fails and lists installed names.

Each changed source prints the same pack and effective-profile review as an install, headed `Pack update review`, and an applied source prints `Updated <pack>.` for each moved pack. Update reviews print a reason only for a pack newly pulled in by a requirement, not a `named` label for existing packs. An update with no widened profile grants applies without asking, including without a terminal. A widening update asks `Apply this widening update? [y/N]` when stdin is a terminal. Declining holds that source and succeeds. Without a terminal, a widening update is held and the command exits 1; `--yes` applies it without asking but still prints the review. A held update prints `Held <packs>: <profile>: <fields>.` and `Review again: rimz packs update <pack>`. A source whose new commit carries an installed pack with a [`rimz` range](#manifest) that excludes the running RimZ is held before any review or question, and `--yes` does not apply it: RimZ prints `Held <packs>: <pack> from <source> at <commit> requires RimZ <range>, but this is RimZ <version>.` for each such pack and a line naming `rimz update`, the source stays at its installed commit, and it is reported under `Pack updates incomplete:` as `update held`. Holds are not stored: the next run recomputes them.

Pinned sources are skipped as ``Skipped <packs>: pinned at <ref>; follow updates again with `rimz packs install <source>`.`` That command selects the source's first installed pack to avoid adding other defaults, as `/<pack>` in a shorthand and `#<pack>` after a URL. Linked sources are skipped as `Skipped <packs>: linked edits show at once.`. An unchanged source reports `Already up to date: <packs>.`. A failed or held source does not stop later sources. Failures are reported after processing the others, under `Pack updates incomplete:`, alongside any host skill-link cleanup failure, and any failure or non-terminal hold exits 1. Successful earlier sources are not rolled back. Staging and consent remain outside the installation-record lock, and a record change before publication refuses that source's commit and requires a fresh review.

## Install or refresh a linked source

For a linked install, use an existing local source directory. The argument must be `.`, `..`, `~`, or start with `/`, `./`, `../`, or `~/`. Use `~/path` for a path under your home; quote it if you want RimZ rather than the shell to expand it from `HOME`, which must then be set. A `~user` spelling or bare relative path is not supported. The canonical path must be valid UTF-8.

Every pack listed in the manifest is installed, regardless of `default`. The source is canonicalized and linked under the agents home's `packs/`; its contents are not copied. Definition, skill, and manifest edits are read on the next load without reinstalling. Newly added pack names require another `install` to enter the record. Refreshing a source adds and drops pack names to match the manifest and keeps exclusions for names still installed. Each installed pack gets one receipt line, `Installed`, `Refreshed`, or `Already up to date:`, followed by `from <SOURCE> (linked).` with the argument as typed. A refresh adds `added:` and `dropped:` lines for names that changed. An unchanged installation succeeds.

```console
$ rimz packs install /home/me/src/rimz-crew
Installed crew from /home/me/src/rimz-crew (linked).
  Next: rimz packs show crew
```

Install refuses a missing directory, a missing or invalid manifest, a source equal to, inside, or containing the agents home, or a pack name already installed from another source. A name collision identifies its owner and the `rimz packs remove <pack>` fix. Load problems such as item conflicts are warnings after a successful install, not a rollback. Unknown manifest keys also warn.

Linked installs do not fetch, show a permission summary, or ask for confirmation; `--yes` is accepted but unnecessary. Unmet requirements are listed with install commands, not fetched. Definitions grant the same capabilities as home definitions; later checkout edits take effect too. See [the security model](../../guide/security.md#what-rimz-changes-on-your-machine).

## List installed packs

Bare `packs` and `packs list` are equivalent. Rows follow source installation order and pack order in the record. `LOADED` counts items whose fate is `loads`, not every shipped file or generated team seat. `PROBLEMS` is the pack's problem count, or `-`. Every problem, including record-wide ones, follows the table on stdout as a `problem:` line; warnings go to stderr as `rimz: warning:` lines. With no installed pack and no problem, the command prints `No packs installed. Install a source: rimz packs install crew`. Listing succeeds even when it reports load problems. Git sources show their shortest reinstall spelling (`crew`, `skills`, `github:o/r`, or the URL), followed by `@<ref>`, the short commit, and `pinned` when pinned. Listing does not check the network for newer commits.

```console
$ rimz packs
PACK  LOADED  SOURCE                           PROBLEMS
crew       7  /home/me/src/rimz-crew (linked)  -
```

`rimz packs list`, `rimz packs show`, and `rimz packs diff` have [routine-command permissions](../agent-support.md#permission-modes). The bare `rimz packs` spelling and mutating verbs do not.

## Show a pack

`show` prints the pack name, its description (omitted when the pack cannot resolve), and `Source:` with the same version identity as `list`, then items grouped by type in the order `agents`, `subagents`, `teams`, `traits`, `skills`, `workflows`, skipping empty types. After the items come `Excluded types: <types>` when a whole type is excluded, a `<type>/<name>: excluded (no longer shipped)` line for each item exclusion the pack no longer ships, and the pack's `problem:` lines. An installed but unusable pack can still be inspected; an unknown pack fails and lists installed names.

```console
$ rimz packs show crew
crew
Local review crew
Source: /home/me/src/rimz-crew (linked)

agents
  claude: loads
  coder: loads

subagents
  reviewer: loads

teams
  forge: loads

traits
  careful: loads

skills
  reflect: loads
  review: loads
```

| Fate | Meaning |
| --- | --- |
| `loads` | Selected by the home/pack chain and loaded. Skill rows describe that chain, not a particular provider's overrides. |
| `overridden by <path>` | Your home definition, configured command, or library skill claims the name. |
| `excluded` | This item has a recorded exclusion. |
| `excluded (type)` | Its whole type is excluded. |
| `conflicts with <pack> (<path>)` | Multiple non-excluded pack copies claim the name, with no home override. No copy wins by bare name. The label lists the other packs' claims, comma-separated, or every claim when all are in this pack. |
| `failed: <message>` | The definition could not load, or the workflow's `workflow.js` did not load (a directory that holds only a table-format `workflow.toml` is refused with the sentence `rimz workflow run` prints); the message names the cause on one line. |

Fates use the current machine configuration and shell environment. As with config loading, skill checks are skipped inside a scoped pane; run `rimz agents validate` from a host shell to check enforced skill lists. A `loads` row does not prove provider executables, credentials, or launch preconditions, and a workflow's does not prove the graph rules `rimz workflow validate` checks.

### JSON

`packs --json` and `packs list --json` return `{packs, problems, warnings}`. Problems and warnings are arrays of `{path, message}`. Each pack has:

| Field | Value |
| --- | --- |
| `name` | Installed pack name. |
| `description` | Live manifest description, or null when the pack cannot resolve. |
| `source`, `linked`, `entry` | Canonical local path or normalized Git URL, whether it is linked, and its entry name under `packs/`. |
| `url` | Git fetch URL as given, without the ref suffix and with shorthand expanded. An older record without a URL reports `source` here. Omitted for linked sources. |
| `ref`, `pinned`, `commit` | Git tag, branch or commit ID; whether explicitly pinned; and the full commit ID. Linked sources have null ref/commit and false pinned. |
| `excluded` | `{types: [...], items: [{type, name}, ...]}`. |
| `counts` | Loaded item counts keyed by all six item types. |
| `problems` | Problems attributed to this pack. See top-level `problems` for record-wide failures. |

`packs show <pack> --json` returns that pack object, not a `{packs: [...]}` wrapper, and adds:

- `items`: `{type, name, path, fate}` rows, including overridden and excluded items. `fate.state` is `loads`, `overridden` (with `path`), `excluded`, `excluded_type`, `conflict` (with `claims: [{pack, path}, ...]` and `message`), or `failed` (with `message`).
- `unshipped_exclusions`: `{type, name}` entries still excluded but absent from the current item inventory.

## Exclude or restore items

An exclusion changes the installation record, not the checkout. `include` reverses it. Select one item with `<pack>:<name>`, or a whole type with `<pack> --type <type>`.

```sh
rimz packs exclude crew:coder --type agents
rimz packs include crew:coder --type agents
```

The receipt is `Excluded` or `Included` with the selection, as `crew:coder --type agents` or `crew --type teams`.

With no `--type`, an item name must match exactly one of the pack's six trees. Several matches fail with the explicit `--type` forms to choose from. No match fails; `include` also accepts a recorded item exclusion even when the pack no longer ships it. A bare pack name without an item or type is refused with the `rimz packs remove <pack>` form.

```console
$ rimz packs exclude crew --type teams
Excluded crew --type teams.
  teams/forge: excluded (type)
$ rimz packs include crew --type teams
Included crew --type teams.
  teams/forge: loads
```

Including one item while its type remains excluded fails with the whole-type include command. Excluding one item while its type is excluded reports it as already excluded and records nothing. Including the type leaves any individual item exclusions in place. Repeating an already-applied change succeeds with an `is already excluded.` or `is already included.` receipt. Receipts show the selected items' new fates and a `conflict opened:` or `conflict resolved:` line for each conflict the change opens or resolves. Excluding a referenced base, trait, parent, child, or skill can make dependent definitions fail; another tier can supply the missing name.

## Customize an item

`customize <pack>:<name>...` writes an override of each target under the agents home, in the shipped item's tree and with its filename. `--type` applies to every target. Every target is checked before any is written, so one refusal leaves no override, receipt, or staged copy behind; two targets that would write the same path refuse with exit 2. Agents and subagents inherit by default: the generated Markdown has `extends: <pack>:<name>`, the shipped description, an explicit `name` when it differs from the filename, and no body. Shipped launch settings and craft keep following the pack; fields you add replace inherited fields and your body follows its prompt. A conflicted item can be customized through its qualified parent.

`--set <field>=<value>`, repeatable, writes the field into each inheriting override and opens no editor: `rimz packs customize crew:brainstormer crew:writer --set model=fable` pins both profiles to one model, replacing an inherited `tier:` or `model:`. The field must be a profile frontmatter field other than `extends` and `name`, which customize writes itself; setting `description` replaces the shipped one. The value is read as one YAML value, so `--set tools='[Read, Grep]'` sets a list. An unknown field, a value that is not one YAML value, a value the profile schema refuses, `--set` with `--copy`, and `--set` on a copy-only item each exit 2 naming the cause.

`--copy` writes the shipped bytes instead of inheriting. Teams, traits, harness bases, skills, and workflows require it. A skill or workflow copies the whole directory, including ancillary files and empty directories; symlinks and other non-regular entries refuse the copy. A failed definition cannot be inherited, but `--copy` can preserve its bytes for repair. Copies stop following changes to the copied file; its parent, trait, and skill references still resolve through the merged chains.

An already-overridden item refuses, naming its winning path and the `diff` and `reset` commands. Any existing file, directory, or symlink at the destination also refuses, and nothing is replaced. Excluded items refuse all three override verbs and name the item or whole-type `include` command. An ambiguous name requires `--type`, as with exclusions.

The receipt is `Created <path> (inherits <pack>:<name>).` or `Created <path> (copy, no longer follows <pack>).`, then `Next:` lines for `rimz packs diff` and, for definitions, `rimz agents validate`, or, for a workflow, `rimz workflow validate <name>`. After printing the receipt and any host skill-link cleanup lines, with both stdin and stdout on terminals, RimZ opens the first nonblank of `$VISUAL` and `$EDITOR` once, parsed as shell words with every written path appended. With no editor, or without both terminals, it prints `Edit <path>` for each. An invalid editor, spawn failure, or nonzero editor exit warns on stderr and then prints the `Edit <path>` lines. With `--set`, no editor opens and no `Edit` line prints. The written override remains and the command succeeds. For a skill, the edit target is its `SKILL.md`, and for a workflow its `workflow.js`. No default editor is chosen.

```sh
rimz packs customize crew:coder --type agents
rimz packs customize crew:review --type skills --copy
rimz packs customize crew:brainstormer crew:writer --set model=fable
rimz packs diff crew:coder --type agents
rimz agents validate
```

## Diff an override

`diff` reads without changing files or pruning links. With no override it prints `<pack>:<name> has no override; shipped at <path>.`. When an inheritable agent or subagent override's own `extends:` is this item's qualified key, it prints `Override inherits <pack>:<name>; fields replace shipped settings, body follows the shipped prompt:` and then the whole override. Other overrides get a unified diff from shipped to yours for each file whose bytes differ: `---` names the shipped path and `+++` the override, with `/dev/null` for a missing side. Skills and workflows compare the union of relative paths, including added and removed files and empty directories, and identical entries print nothing; a symlink diff renders `symlink to <target>` without reading its target, and other non-regular entries refuse the diff. Added and removed empty directories print `Empty directory added: <override path>` and `Empty directory removed: <override path>`, an entry whose kind changed prints `Entry kind differs: <override path> (shipped <kind>, override <kind>)`, and a file pair that is not UTF-8 text prints `Binary files differ: <override path>`. When no entry differs, it prints `<pack>:<name> override at <path> matches the shipped item.`. A configured-command override prints `Overridden by configured command <name> in <config path>.`. Differences and matching overrides both exit 0.

## Reset an override

`reset <pack>:<name>` removes the winning override only when it is directly in the item's own home tree. A cross-tree definition or configured command refuses and names the path. When a linked home tree makes that entry resolve to, or contain, the shipped item itself, reset refuses and names both paths without removing anything. A home definition symlink or skill-directory symlink loses only the link, never its target. The command asks no confirmation: inspect with `diff` first. Each receipt is `Removed <path>.` followed by the item's resulting fate when it remains in the reloaded inventory. An item with no override prints `<target> already has no eligible override to reset.` and succeeds.

```sh
rimz packs reset crew:coder --type agents
```

### Remove identical home copies

`reset --identical` removes only byte-identical home overrides. A definition compares as one file; a skill or workflow must have the same relative regular-file paths, bytes, and empty directories, including ancillary files. Inner symlinks and other non-regular entries keep the skill or workflow. Differing overrides stay, each listed as `Kept <pack>:<name> (<type>); diff: rimz packs diff ...`, without the command when the name holds NUL, which no argument can carry. The installation record is unchanged, and repeating the command removes nothing more unless files have changed.

With a bare pack, `--identical` is required. Optional `--type` limits the pass to one tree. A pack-wide pass keeps cross-tree and configured-command claims, linked-tree entries that resolve to shipped items, and overrides with read or comparison errors, each listed as `Kept <pack>:<name> (<type>): <reason>`, and continues with the other items. Both pack-wide and item-specific `reset --identical` decide shared home entries once and remove a shared entry only when every eligible item sharing it matches; an item-specific reset still refuses unremovable paths and fails fast on errors. If a proven-identical entry cannot be removed, host skill-link cleanup still runs and completed receipts still print before the command exits 1 with `Pack reset incomplete`. Receipts use the reloaded inventory, so removing one shared home claim can expose a pack conflict rather than a loading item.

```sh
rimz packs reset crew --identical
rimz packs reset crew --type skills --identical
rimz packs reset crew:coder --type agents --identical
```

A successful Git or linked install prints ``<pack>: <N> identical overrides; remove with `rimz packs reset <pack> --identical`.`` (`override` when there is one) for each installed pack that has any, counting removable home entries under the same shared-entry rule as `reset --identical`. Installation never removes those files automatically. See [moving a home crew into a pack](../../guide/configuration.md#moving-a-home-crew-into-a-pack).

## Remove a pack and clean up links

`remove` stops loading one installed pack and prints `Removed <pack> from <source>.`. If it was the source's last pack, RimZ also drops the source record and entry link. It never deletes a linked checkout. An owned Git checkout survives removal until a later installation-record mutation collects it. Dependencies are not removed. Reinstalling uses the usual selection rule (all packs for linked sources; defaults or a selector for Git).

```console
$ rimz packs remove crew
Removed crew from /home/me/src/rimz-crew.
$ rimz packs
No packs installed. Install a source: rimz packs install crew
```

Every successful mutating verb (`install`, `update`, `remove`, `exclude`, `include`, `customize`, and `reset`), including an already-applied change, prunes obsolete RimZ-owned host skill links across native provider roots and declared account homes. Receipts name removed links as `Skill links removed from <root>: <names>`. When the accounts configuration cannot be read, only native provider roots are pruned and the cleanup counts as incomplete. Mutations add no links; a later host launch creates them. Foreign entries are untouched. Ownership and precedence are in [configuration](../../guide/configuration.md#skills).

Installation-record mutations (`install`, `update`, `remove`, `exclude`, and `include`) also repair pack entries and collect retired checkouts. `customize` and `reset` write only home overrides; they do not change the installation record or collect checkouts.

The record commits before entry cleanup. For `remove`, a repair or collection failure warns but does not prevent removal of a broken source. For `install`, `update`, `exclude`, and `include`, the same failure refuses the command before the record changes. An entry-link cleanup failure still prints the removal receipt and a warning: the unrecorded entry is ignored. Incomplete host skill-link cleanup exits 1 with `host skill link cleanup is incomplete`; it does not undo a committed pack change. `rimz uninstall` removes owned library and pack skill links but keeps `packs/` in every mode.

## Manifest

`rimz-packs.toml` lives at the source root. Each pack directory can contain `agents/`, `subagents/`, `teams/`, `traits/`, `skills/<name>/SKILL.md`, and `workflows/<name>/workflow.js`, using the same item formats as the home trees (except that pack and workflow-embedded definitions refuse written `env:`; set `env:` in a home definition instead, see [agent and subagent keys](../definitions.md#agent-and-subagent-keys)). An installed workflow directory `workflows/<name>/` may also hold [workflow-embedded definitions](../definitions.md#workflow-embedded-definitions) under `agents/<profile>.md` and `subagents/<profile>.md`; they load when that workflow is active (not excluded, conflicted, or overridden by a home workflow of the same name), appear in the install and update profile review, and fail that workflow item in `rimz packs show` and the install or update review when any embedded definition fails to load (recording each broken file under the pack's problems). A directory under `workflows/` that holds neither a `workflow.js` nor a table-format `workflow.toml`, or whose name starts with `.`, is not an item; one that holds only the `workflow.toml` is an item that fails with the table-format refusal. A pack workflow runs by name as a repository or home one does, with trusted `.rimz/workflows/` winning first and the home copy winning over packs ([run a workflow](./workflow.md#run-a-workflow)).

```toml
[[pack]]
name = "crew"
description = "Local review crew"
path = "."
default = true
requires = ["skills/essentials"]
rimz = ">=0.4"
```

| Field | Contract |
| --- | --- |
| `name` | Required string, `[A-Za-z0-9_-]+`, unique in the manifest and across installed sources. |
| `description` | Required string, nonempty after trimming. |
| `path` | Required relative path to an existing directory inside the source, after both lexical normalization and symlink resolution. Paths must be unique, including canonical aliases. `.` selects the source root. |
| `default` | Optional boolean, default false. Selects the packs installed by a bare Git source; when none is true, all are selected. Does not filter linked installs. |
| `requires` | Optional array of sibling names, `crew/<pack>`, `skills/<pack>`, or `github:<owner>/<repo>/<pack>`, without refs or URLs. Git installs resolve them transitively; linked installs only report unmet requirements. Malformed entries warn and are skipped. |
| `rimz` | Optional Cargo version-requirement string, checked against the running RimZ package version (without its `+g<rev>` build suffix). A Git install or update refuses a commit whose range excludes the running version ([install](#install-from-git), [update](#update-git-sources)). A pack already installed that the running version falls outside of warns and still loads; malformed or blank requirements warn and are ignored. |

Requirements accept comma-separated comparators (`>=0.4, <0.6`), caret (`^`), tilde (`~`), exact (`=`), and wildcard (`*`) ranges. A bare `0.4` means `^0.4`: `>=0.4.0, <0.5.0`. A pre-release RimZ version matches only a requirement that explicitly names a compatible pre-release. An unsupported-version warning names `rimz packs update <pack>` for unpinned Git sources, the pin and an unpinning `rimz packs install <source>` command for pinned sources, or the linked checkout path to update. It appears at room entry, in `rimz packs list`, `rimz agents validate`, and install or update review. It does not fail validation or withhold the installed pack's definitions or skills. Doctor shows the room's recorded warning under MULTIPLEXER; a supervised entry into an existing room keeps its previous warnings until the next normal start or attach.

At least one `[[pack]]` is required. Missing required fields, wrong types, unsafe or duplicate names, escaping or duplicate paths, and missing directories refuse installation. Unknown keys at any level warn and otherwise load. A broken live manifest withholds its source's packs. An unusable pack directory, or a recorded pack the manifest no longer lists, withholds that pack while other valid recorded packs can still load. The unlisted case names `rimz packs remove <pack>` as one fix. A pack skill read error withholds that pack's skills, not the library or other packs. A withheld healthy skill's row names the broken skill; the pack's problem carries the read error. Excluded and overridden skill copies are not read. A failed pack definition or skill's error names the `rimz packs exclude` command that sets it aside, whether it failed on a reserved launch name, an invalid team definition, a field its definition cannot take, or a `SKILL.md` it cannot read. Those problems fail `rimz agents validate` and reach room-entry warnings and `rimz doctor`, without refusing unrelated launches. A failed workflow is a problem in `rimz packs` output only. It holds no update and still claims its name, and `rimz workflow run` and `rimz workflow validate` refuse it with the loader's full error. Home-only namespace reservations remain in force, including a home team `<x>-fast` when a pack supplies profile `x`; see [definition failures](../definitions.md#validation-and-failures).

## Layout and installation record

The agents home is `~/.rimz` by default. `RIMZ_HOME` moves it with the rest of RimZ; `RIMZ_AGENTS_HOME` overrides it for definitions, the skill library, workflows, and packs alone. `rimz paths` prints `agents home`; packs always live in its `packs/` child.

| Path under the agents home | Meaning |
| --- | --- |
| `packs/<entry>` | Stable symlink with an absolute canonical target for a linked directory, or a relative `.checkouts/<entry>-<commit>` target for an owned Git checkout. The first 128 characters of the source basename have characters outside `[A-Za-z0-9_-]` replaced by `-`, falling back to `source` if empty; recorded entry collisions add `-2`, `-3`, and so on. |
| `packs/.checkouts/<entry>-<commit>` | RimZ-owned Git checkout, including `.git`, named by the full commit ID. |
| `packs/.checkouts/<entry>-<commit>.lock` | Coordination file for the checkout's in-flight hold; garbage collection skips held checkouts, removes each collected checkout's lock, and collects unheld orphan locks. |
| `packs/installed.json` | Version-1 source identities, refs, pins, commits, installed pack names, and exclusions. |
| `packs/installed.lock` | Serializes record read-modify-write mutations. |

Edits inside a RimZ-owned Git checkout survive an update or reinstall to the same commit, because RimZ reuses that checkout. They are lost when the pack moves to another commit and the old checkout is collected. `rimz doctor` reports these edits in PACKS, including a moved HEAD; ignored files do not warn, and linked sources are not inspected. Preserve item edits with [`rimz packs customize --copy`](#customize-an-item), merging into an existing home override instead when one already wins. Keep non-item checkout changes separately. After preserving changes, restore a modified checkout with `git -C <checkout> reset --hard <recorded-commit> && git -C <checkout> clean -fd`. For an unreadable checkout, delete its checkout directory and run the reported `rimz packs install <source>` command (including `@<ref>` for a pin); reinstalling retains recorded packs and exclusions but recreates a checkout whose readiness marker is gone. The command selects the source's first installed pack, as `/<pack>` in a shorthand and `#<pack>` after a URL.

The record shape for the linked source above is:

```json
{
  "version": 1,
  "sources": [
    {
      "entry": "rimz-crew",
      "source": "/home/me/src/rimz-crew",
      "linked": true,
      "ref": null,
      "pinned": false,
      "commit": null,
      "packs": [
        {
          "name": "crew",
          "excluded": {"types": [], "items": []}
        }
      ]
    }
  ]
}
```

A Git source instead records its normalized identity in `source`, its fetch URL in `url`, `linked: false`, a ref, `pinned` (default false for older records), and a full 40-hex commit. Older Git records without `url` use `source` as their fetch URL. Linked records omit `url`. The record version stays 1; older binaries ignore `pinned` and `url` and can still load or unlink the entry.

A missing record is empty. Unknown record fields are ignored; a version above 1 withholds the whole pack tier with a newer-RimZ problem. The record is the commit point: install syncs a new Git tree and publishes the entry before the record, and removal rewrites the record before unlinking the final entry. Entries absent from the record never load and can be replaced by a later install. Mutations attempt to repair Git entries to the recorded commit before collecting unreferenced, unheld checkouts; removal warns on a maintenance failure and still commits. Both an entry's old target and the recorded checkout survive that repair pass. A checkout retired by publication lives until the next installation-record mutation, preserving a running scoped agent's mounted skills through that command, however many sources it moves; after a later collection, restart that agent. The durability discipline is in [store internals](../../internals/store.md#write-classes).

A linked checkout under `/tmp` or `/var/tmp` is hidden from scoped agents running `rimz` inside their mount view, because their temp unit replaces those paths. Test such a checkout from a host shell, or keep it outside those temporary trees for scoped use.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Listed or showed an installed pack, even with load problems; ran a diff, whether different, identical, or without an override; committed a mutation and completed host skill-link cleanup; declined an install or widening update on a terminal; skipped pinned and linked update sources; or ran `update` with nothing installed. Already-applied changes, including a reset with no eligible override, also succeed. An editor failure keeps the new override and succeeds. |
| `1` | Unknown pack or selector, missing item, a pack-wide `reset --identical` that could not remove a proven-identical entry, an excluded override target, an already-overridden customize target, an existing customize destination, inheriting a failed item, a reset outside the item's own home tree, of a configured command, or through a linked home tree to the shipped item itself, invalid source or manifest, missing Git ref/tag, fetch failure or timeout, a changed record before commit, Git install without a terminal or `--yes`, a widening update held without a terminal or `--yes`, an install or update held because a pack's `rimz` range excludes the running RimZ, any failed update source (the others still apply), overlapping agents home, a pack name owned by another source, an `include` of one item whose type is excluded, record/I/O failure, or incomplete post-commit host skill-link cleanup. |
| `2` | Invalid CLI syntax, pack name, item type, or source spelling; empty or ambiguous item name; a `customize` or `diff` target without `:<name>`; a copy-only customize target without `--copy`; a customize `--set` that names an unknown or customize-written field, holds no single YAML value or one the profile schema refuses, or comes with `--copy` or a copy-only target; two customize targets writing one path; a bare `reset <pack>` without `--identical`; or an exclusion request with neither item nor type. |
