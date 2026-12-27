import { homedir } from 'node:os';
import { join } from 'node:path';
import { parseArgs } from 'node:util';
import { measureLogs, summarize } from './delegation.mjs';

const { values } = parseArgs({
  options: {
    since: { type: 'string' },
    before: { type: 'string' },
    sessions: { type: 'string' },
    strict: { type: 'boolean' },
    details: { type: 'boolean' },
    requests: { type: 'boolean' },
  },
});
const since = Date.parse(values.since);
const before = values.before === undefined ? Date.now() : Date.parse(values.before);
if (!(before > since)) throw Error('Use --since <ISO timestamp> and optionally --before <later ISO timestamp>.');
const data = process.env.MIXDOG_DATA_DIR || join(process.env.MIXDOG_HOME || join(homedir(), '.mixdog'), 'data');
const report = await measureLogs(values.sessions ?? join(data, 'sessions'), since, before, values.strict, {
  details: values.details,
});
console.log(JSON.stringify({ since, before, ...summarize(report, values.requests) }, null, 2));
