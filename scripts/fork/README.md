# This fork's own prompts

`overlay/` holds the prompt text and the two workers (`advanced-worker-2`, `senior-worker-2`) that only this fork uses. The
shipped files under `src/` stay as upstream has them, so a sync does not conflict over wording. The app reads a file in the
user's data directory before the shipped one, and `overlay.mjs install` puts the overlay there.

## After installing or updating the app

```sh
node scripts/fork/overlay.mjs status    # what differs; changes nothing
node scripts/fork/overlay.mjs install
```

- Run it on each machine, after each update: a changed skill is copied whole, so an old copy would hide the update.
- When coming from a build that shipped these files (`fc46b8815d`), install the new app first. The older one moves copies
  equal to its own to `backups/`.
- A file edited in the app is kept, with the rest of its agent, workflow or skill folder, and reported. `--replace` backs it
  up and overwrites it.
- `status` also lists other files in `rules/`. They hide the shipped rule of that name, so delete the ones no longer wanted.
- Saved models and the on or off choice of the two workers carry over. On a machine that never had them they start on, as any
  user agent does. Labels made from the id read "Advanced Worker 2" and "Senior Worker 2".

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
