// Only the throwaway validation launcher uses this preload. This kernel denies AF_UNIX,
// which Electron's POSIX single-instance implementation needs. The parent flock process
// holds this profile's exclusive kernel file lock for the Electron child's whole lifetime.
// Electron registers its built-in module after NODE_OPTIONS preloads. Its ESM app
// entry evaluates after this next tick; ordinary Node helper processes are untouched.
if (process.type === 'browser') {
  process.nextTick(() => {
    const { app } = require('electron');
    if (app) adapt(app);
  });
}
function adapt(app) {
  const path = require('node:path');
  const { spawnSync } = require('node:child_process');
  const profile = process.env.MIXDOG_DESKTOP_USER_DATA;
  const lock = process.env.MIXDOG_UI_VALIDATION_SINGLETON;
  if (!profile || !lock || lock !== path.join(profile, 'validation-instance.lock')) {
    throw new Error('the single-instance adapter requires its owned validation profile lock');
  }
  const checked = spawnSync('/usr/bin/flock', ['--exclusive', '--nonblock', lock, '/bin/true'], { stdio: 'ignore' });
  if (checked.status !== 1) throw new Error('the validation parent does not hold the exclusive profile lock');
  app.requestSingleInstanceLock = () => true;
  console.error('[validation-launcher] the parent flock holds the isolated profile exclusively; no native AF_UNIX singleton socket is created');
}
