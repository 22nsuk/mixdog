import { useEffect, useState } from 'react';
import type { DesktopApi } from '../shared/contract';
import type { QualitySample } from '../shared/usage-quality';
import { t } from './i18n';
import { statsCount, statsPercent } from './usage-stats-model';
import { StatCard } from './UsageStatsSurface';

type Read = NonNullable<DesktopApi['readUsageQuality']>;

function Rate({
  label,
  part = 0,
  total = 0,
  unknown = 0,
}: {
  label: string;
  part?: number;
  total?: number;
  /** Cases the sample could not settle either way; they stay in the total and only bound the rate. */
  unknown?: number;
}) {
  const fraction = `${statsCount(part)} / ${statsCount(total)}`;
  const note = unknown ? `${fraction} · ${t('Unknown results')} ${statsCount(unknown)}` : fraction;
  const least = statsPercent(part / total);
  const value = !total ? '—' : unknown ? `${least}–${statsPercent((part + unknown) / total)}` : least;
  return <StatCard label={label} value={value} note={note} detail={label} />;
}

function Results({ sample }: { sample: QualitySample }) {
  const [model, select] = useState('');
  const [legacy, showLegacy] = useState(!sample.counts.calls && !!sample.legacy.counts.calls);
  const group = legacy ? sample.legacy : sample;
  const counts = group.byModel[model] ?? group.counts;
  const tools = Object.keys(counts)
    .filter((k) => k.startsWith('calls.'))
    .map((k) => k.slice(6))
    .sort((a, b) => counts[`calls.${b}`] - counts[`calls.${a}`]);
  const { sessions, counts: all } = sample;
  return (
    <>
      <div className="stats-controls">
        <span>
          {t('Sessions')} {statsCount(sessions)} · {t('Messages')} {statsCount(all.messagesSampled)} /{' '}
          {statsCount(all.messagesSampled + all.messagesOutsideSample)} · {t('Compactions')}{' '}
          {statsCount(all.compactions)}
        </span>
      </div>
      {!!sample.legacy.counts.calls && (
        // biome-ignore lint/a11y/useSemanticElements: the app's segmented switch is a div group; a fieldset would change the DOM
        <div className="mx-segmented mx-segmented-compact" role="group" aria-label={t('Tools')}>
          {[false, true].map((old) => (
            <button
              type="button"
              key={String(old)}
              aria-pressed={legacy === old}
              onClick={() => {
                showLegacy(old);
                select('');
              }}
            >
              {old ? t('Legacy git / github') : t('Current')} ·{' '}
              {statsCount((old ? sample.legacy : sample).counts.calls ?? 0)}
            </button>
          ))}
        </div>
      )}
      {/* biome-ignore lint/a11y/useSemanticElements: the app's segmented switch is a div group; a fieldset would change the DOM */}
      <div className="mx-segmented mx-segmented-compact" role="group" aria-label={t('Model')}>
        {['', ...Object.keys(group.byModel).sort()].map((id) => (
          <button key={id} type="button" aria-pressed={model === id} onClick={() => select(id)}>
            {id === 'other' ? t('Other') : id === 'unknown' ? t('Unknown') : id || t('All')}
          </button>
        ))}
      </div>
      <div className="stats-controls">
        <span>
          {t('Requests')} {statsCount(counts.calls ?? 0)} · {t('Results')} {statsCount(counts.completed ?? 0)} ·{' '}
          {t('Ambiguous retries')} {statsCount(counts.ambiguousRetries ?? 0)}
        </span>
      </div>
      <div className="stats-cards">
        <Rate label={t('Tool error rate')} part={counts.errors} total={counts.completed} />
        <Rate
          label={t('Rereads after edits')}
          part={counts.immediateRereads}
          total={(counts.successfulPathEdits ?? 0) - (counts.rereadUnobserved ?? 0)}
          unknown={counts.rereadUnknownResult}
        />
        <Rate label={t('Unchanged retries per error')} part={counts.unchangedAfterError} total={counts.errors} />
        <Rate
          label={t('Normal tool responses after argument changes')}
          part={counts.changedPairNormal}
          total={counts.changedPairCompleted}
        />
        <Rate label={t('Repeated searches')} part={counts.repeatedSearches} total={counts.searches} />
        <Rate label={t('Todo share')} part={counts['calls.todo']} total={counts.calls} />
      </div>
      {!!counts.changedAfterError && (
        <div className="stats-controls">
          <span>
            {t('Same action and target')} {statsCount(counts.sameTarget ?? 0)} · {t('State checks')}{' '}
            {statsCount(counts.stateCheck ?? 0)} · {t('Other actions')} {statsCount(counts.differentAction ?? 0)} ·{' '}
            {t('Different targets')} {statsCount(counts.differentTarget ?? 0)} · {t('Unknown targets')}{' '}
            {statsCount(counts.unknownTarget ?? 0)} · {t('Unknown results')}{' '}
            {statsCount(counts.followupUnknownResult ?? 0)}
          </span>
          {!!(counts.shellExitZero || counts.shellExitNonzero || counts.shellQueued || counts.shellBackground) && (
            <span>
              {t('Shell exit code')} 0 · {statsCount(counts.shellExitZero ?? 0)} / ≠0 ·{' '}
              {statsCount(counts.shellExitNonzero ?? 0)} · {t('Queued')} {statsCount(counts.shellQueued ?? 0)} ·{' '}
              {t('Background')} {statsCount(counts.shellBackground ?? 0)}
            </span>
          )}
        </div>
      )}
      {tools.length ? (
        <div className="usage-table-shell">
          <table className="usage-table quality-table" aria-label={t('Tools')}>
            <thead>
              <tr>
                <th scope="col">{t('Tool')}</th>
                <th scope="col">{t('Requests')}</th>
                <th scope="col">{t('Results')}</th>
                <th scope="col">{t('Errors')}</th>
                <th scope="col">{t('Tool error rate')}</th>
              </tr>
            </thead>
            <tbody>
              {tools.map((name) => {
                const completed = counts[`completed.${name}`] ?? 0;
                const errors = counts[`errors.${name}`] ?? 0;
                return (
                  <tr key={name}>
                    <td>{name === 'other' ? t('Other') : name}</td>
                    <td>{statsCount(counts[`calls.${name}`])}</td>
                    <td>{statsCount(completed)}</td>
                    <td>{statsCount(errors)}</td>
                    <td>{completed ? statsPercent(errors / completed) : '—'}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      ) : (
        <p>{t('No results')}</p>
      )}
    </>
  );
}

export function UsageQuality({ read, ssh }: { read: Read; ssh: boolean }) {
  const [filters, setFilters] = useState({ date: '', latest: false });
  const [query, apply] = useState(filters);
  const dirty = filters.date !== query.date || filters.latest !== query.latest;
  const [result, setResult] = useState<{ source: Read; query: typeof query; sample?: QualitySample }>();
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const since = query.date ? new Date(`${query.date}T00:00:00`).getTime() : undefined;
    void read(signal, { since, position: query.latest ? 'latest' : 'first' }).then(
      (sample) => {
        if (!signal.aborted) setResult({ source: read, query, sample });
      },
      () => {
        if (!signal.aborted) setResult({ source: read, query });
      }
    );
    return () => controller.abort();
  }, [read, query]);
  const ready = result?.source === read && result.query === query;
  const sample = ready ? result.sample : undefined;
  return (
    <div className="stats-surface usage-quality" aria-busy={!ready}>
      <div className="stats-controls">
        <span>
          {ssh ? t('Remote') : t('Local')} ·{' '}
          {t(
            'Up to 10 idle sessions from the first 100 listed. Sampling uses the available model context after compaction.'
          )}
        </span>
      </div>
      <form
        className="stats-controls"
        onSubmit={(event) => {
          event.preventDefault();
          apply({ ...filters });
        }}
      >
        <label>
          {t('Created on or after')}{' '}
          <input
            type="date"
            value={filters.date}
            onInput={(e) => setFilters({ ...filters, date: e.currentTarget.value })}
          />
        </label>
        <select
          aria-label={t('Messages')}
          value={filters.latest ? 'latest' : 'first'}
          onChange={(e) => setFilters({ ...filters, latest: e.target.value === 'latest' })}
        >
          <option value="first">{t('First 100 messages')}</option>
          <option value="latest">{t('Latest 100 messages')}</option>
        </select>
        <button type="submit" className="mx-button is-sm" disabled={!ready && !dirty}>
          {dirty ? t('Apply') : t('Refresh')}
        </button>
      </form>
      {!dirty && !ready && <span role="status">{t('Loading…')}</span>}
      {!dirty && ready && !sample && <span role="alert">{t("Couldn't load usage.")}</span>}
      {!dirty && !!sample?.unavailable && (
        <span role="status">{`${t('Sessions unavailable')} · ${statsCount(sample.unavailable)}`}</span>
      )}
      {!dirty &&
        sample &&
        (sample.sessions ? <Results sample={sample} /> : !sample.unavailable && <p>{t('No results')}</p>)}
    </div>
  );
}
