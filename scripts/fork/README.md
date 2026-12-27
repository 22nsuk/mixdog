# This fork's own prompts

`overlay/` holds the prompt text and the two workers (`advanced-worker-2`, `senior-worker-2`) that only this fork uses. The
shipped files under `src/` stay as upstream has them, so a sync does not conflict over wording. The app reads a file in the
user's data directory before the shipped one, and `overlay.mjs install` puts the overlay there.

## After installing or updating the app

```sh
node scripts/fork/overlay.mjs status    # what differs; changes nothing
node scripts/fork/overlay.mjs install
```

- Run it on each machine, and again after each update.
- When coming from a build that shipped these files (`fc46b8815d`), install the new app first. The older one moves copies
  equal to its own to `backups/`, which `install` then takes for files you deleted.
- A file edited in the app is kept, with the rest of its agent or workflow folder, and reported. `--replace` backs it up and
  overwrites it.
- What was installed and is gone since stays away, such as an agent deleted for good or a rule set back to the shipped one.
  `--restore agents/senior-worker-2` brings one back, by the name `status` shows. This needs an earlier install to go by: what
  was deleted before the first one is written like anything missing.
- `status` also lists the other shipped rules that a file in `rules/` replaces. Delete the ones no longer wanted.
- Saved models and the on or off choice of the two workers carry over. On a machine that never had them they start on, as any
  user agent does. Labels made from the id read "Advanced Worker 2" and "Senior Worker 2".

## Switching overlays

Use a separate worktree for each overlay. By default the installer identifies the source by a hash of the
absolute overlay directory. If you switch branches in one directory or copy an overlay to a temporary
directory on another machine, give each variant its own stable, nonempty label in `scripts/fork/overlay-source`.
Keep that file beside `overlay/` and copy it with the installer. Two variants in the same directory without
distinct labels count as the same source.

An older hash-only record has an unknown source. If `status` reports a source change, first check that
the selected overlay contains the updates you want to keep. Run `install --switch-source` to migrate.
The installer backs up the previous record and affected files under `backups/` before writing anything.
This check includes edited, archived and deleted units, even when none of their files will be written.
A partial edit or deletion protects the entire agent or workflow folder, even if the incoming files match that change.
A switch keeps those units and remembers deletions even if the new overlay omits the path. Later replacing
or restoring a unit kept from another source requires `--switch-source` again along with `--replace` or
`--restore`. Archives stay untouched. The same source check applies to `uninstall`, which explicitly forgets
deletions. Use the updated installer on both sides. Older versions do not check sources.

## Which files are the installer's

`install` records the content and source hashes for each path in `fork-overlay.json` in the data directory. A file that was already there with the same
content is recorded too, whoever put it there: later installs update it and `uninstall` deletes it. A same-source `uninstall` makes no
backup, since the text is in `overlay/`. A linked folder is written and emptied through the link, which itself stays. It leaves edited files alone and forgets what you had deleted, so an install after it
starts afresh.

## After merging upstream

`overlay-base.json` records the shipped version each overlay file was compared with. When upstream changes one,
`overlay.test.mjs` fails and names it. Compare the two, carry over what matters, then run:

```sh
node scripts/fork/overlay.mjs accept
```

## Changing the text

Edit the file under `overlay/`, not under `src/`. A file for `rules/shared/` has no front matter: its conditions come from the
shipped file. Do not add hashes of these files to `src/defaults/shipped-history.json`, or the app would move the installed
copies to `backups/`. Formatters rewrite Markdown, so do not run one over this folder.

Skills do not go here. A user's copy of a skill has its own switches in the app, so one that was off or for manual use only
would come back on, and the copy would hide every update of the shipped folder. This fork's changes to skills stay in
`src/defaults/skills/`.
