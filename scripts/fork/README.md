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

## Which files are the installer's

`install` records what it wrote in `fork-overlay.json` in the data directory. A file that was already there with the same
content is recorded too, whoever put it there: later installs update it and `uninstall` deletes it. `uninstall` makes no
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
