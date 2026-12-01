import { useTranslation } from 'react-i18next';
import { Icon } from '../components/Icon';
import type { AppTab } from '../state/useAppState';
import { PageHeader } from './_atoms';

type ToolEntry = { id: string; icon: string; title: string; hint: string; open: () => void };

export function Tools({ onOpen, onTryText, onOpenAudioFile, onOpenSavedDrafts }: {
  onOpen: (tab: AppTab) => void; onTryText: () => void;
  onOpenAudioFile: () => void; onOpenSavedDrafts: () => void;
}) {
  const { t } = useTranslation();
  const primaryTools: ToolEntry[] = [
    { id: 'selectionAsk', icon: 'selectionAsk', title: 'nav.selectionAsk', hint: 'tools.selectionAsk', open: () => onOpen('selectionAsk') },
    { id: 'translation', icon: 'translate', title: 'translation.title', hint: 'tools.translation', open: () => onOpen('translation') },
  ];
  const moreTools: ToolEntry[] = [
    { id: 'text-workspace', icon: 'style', title: 'simpleTextWorkflow.workspace', hint: 'simpleTextWorkflow.workspaceHint', open: onTryText },
    { id: 'audio-file', icon: 'mic', title: 'audioFile.title', hint: 'audioFile.entryHint', open: onOpenAudioFile },
    { id: 'saved-text', icon: 'history', title: 'textDraft.title', hint: 'simpleTextWorkflow.savedHint', open: onOpenSavedDrafts },
  ];
  return <>
    <PageHeader title={t('nav.tools')} />
    <ToolGrid entries={primaryTools} />
    <section aria-labelledby="more-tools-heading" style={{ marginTop: 24 }}>
      <h2 id="more-tools-heading" style={{ margin: '0 0 10px', fontSize: 13, color: 'var(--ol-ink-3)' }}>{t('firstUse.moreTools')}</h2>
      <ToolGrid entries={moreTools} compact />
    </section>
    <style>{`
      .ol-tool-card:hover { border-color: var(--ol-ink-4) !important; }
      .ol-tool-card:focus-visible { outline: 2px solid var(--ol-ink-3); outline-offset: 3px; }
      @media (max-width: 760px) { .ol-tools-grid { grid-template-columns: minmax(0, 1fr) !important; } }
    `}</style>
  </>;
}

function ToolGrid({ entries, compact = false }: { entries: ToolEntry[]; compact?: boolean }) {
  const { t } = useTranslation();
  return <div className="ol-tools-grid" style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: 12 }}>
    {entries.map(tool => <button key={tool.id} type="button" onClick={tool.open}
      className="ol-tool-card" data-tool={tool.id} style={{
        display: 'flex', alignItems: 'center', gap: 14, textAlign: 'left', padding: compact ? '12px 14px' : 20,
        background: 'var(--ol-surface)', border: '0.5px solid var(--ol-line)',
        borderRadius: 'var(--ol-r-lg)', color: 'var(--ol-ink)', cursor: 'pointer',
        boxShadow: compact ? undefined : 'var(--ol-shadow-sm)', font: 'inherit', minWidth: 0,
      }}>
      <Icon name={tool.icon} size={compact ? 17 : 21} style={{ color: 'var(--ol-ink-3)', flexShrink: 0 }} />
      <span style={{ flex: 1, minWidth: 0 }}>
        <span style={{ display: 'block', fontWeight: 600, marginBottom: compact ? 0 : 5 }}>{t(tool.title)}</span>
        {!compact && <span style={{ display: 'block', fontSize: 12, lineHeight: 1.6, color: 'var(--ol-ink-3)' }}>{t(tool.hint)}</span>}
      </span>
      <Icon name="chevRight" size={15} style={{ color: 'var(--ol-ink-4)', flexShrink: 0 }} />
    </button>)}
  </div>;
}
