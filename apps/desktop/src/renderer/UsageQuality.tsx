import { useEffect, useState } from 'react';
import type { DesktopApi } from '../shared/contract';
import type { QualitySample } from '../shared/usage-quality';
import { t } from './i18n';
import { statsCount, statsPercent } from './usage-stats-model';
import { StatCard } from './UsageStatsSurface';

type Read = NonNullable<DesktopApi['readUsageQuality']>;

function Rate({ label, part = 0, total = 0 }: { label: string; part?: number; total?: number }) {
  const fraction = `${statsCount(part)} / ${statsCount(total)}`;
  return <StatCard label={label} value={total ? statsPercent(part / total) : '—'} note={fraction} detail={label} />;
}

function Results({ sample }: { sample: QualitySample }) {
  const [model, select] = useState('');
  const counts = sample.byModel[model] ?? sample.counts;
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
      <fieldset className="stats-ranges" aria-label={t('Model')}>
        {['', ...Object.keys(sample.byModel).sort()].map((id) => (
          <button
            key={id}
            type="button"
            className={model === id ? 'stats-range is-active' : 'stats-range'}
            aria-pressed={model === id}
            onClick={() => select(id)}
          >
            {id === 'other' ? `${t('Other')} / ${t('Unknown')}` : id || t('All')}
          </button>
        ))}
      </fieldset>
      <div className="stats-cards">
        <Rate label={t('Tool error rate')} part={counts.errors} total={counts.completed} />
        <Rate label={t('Rereads after edits')} part={counts.immediateRereads} total={counts.successfulPathEdits} />
        <Rate label={t('Unchanged retries per error')} part={counts.unchangedAfterError} total={counts.errors} />
        <Rate
          label={t('Success after changing arguments')}
          part={counts.changedRetrySuccess}
          total={counts.changedRetryCompleted}
        />
        <Rate label={t('Repeated searches')} part={counts.repeatedSearches} total={counts.searches} />
        <Rate label={t('Todo share')} part={counts['calls.todo']} total={counts.calls} />
      </div>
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
  const [revision, refresh] = useState(0);
  const [result, setResult] = useState<{ source: Read; revision: number; sample?: QualitySample }>();
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    void read(signal).then(
      (sample) => {
        if (!signal.aborted) setResult({ source: read, revision, sample });
      },
      () => {
        if (!signal.aborted) setResult({ source: read, revision });
      }
    );
    return () => controller.abort();
  }, [read, revision]);
  const ready = result?.source === read && result.revision === revision;
  const sample = ready ? result.sample : undefined;
  return (
    <div className="stats-surface usage-quality" aria-busy={!ready}>
      <div className="stats-controls">
        <span>
          {ssh ? t('Remote') : t('Local')} · {t('First 100 messages per session, up to 10 recent idle sessions.')}
        </span>
        <button type="button" className="stats-range" disabled={!ready} onClick={() => refresh((n) => n + 1)}>
          {t('Refresh')}
        </button>
      </div>
      {!ready && <span role="status">{t('Loading…')}</span>}
      {ready && !sample && <span role="alert">{t("Couldn't load usage.")}</span>}
      {!!sample?.unavailable && (
        <span role="status">{`${t('Sessions unavailable')} · ${statsCount(sample.unavailable)}`}</span>
      )}
      {sample && (sample.sessions ? <Results sample={sample} /> : !sample.unavailable && <p>{t('No results')}</p>)}
    </div>
  );
}
