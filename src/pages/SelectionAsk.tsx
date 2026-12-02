import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Btn, Card, PageHeader } from './_atoms';
import { qaWindowOpen } from '../lib/ipc';
import { useHotkeySettings } from '../state/HotkeySettingsContext';
import { formatComboLabel } from '../lib/hotkey';
import { QaPreparation, useQaPreparation } from '../components/QaPreparation';

export function SelectionAsk() {
  const { t } = useTranslation();
  const preparation = useQaPreparation();
  const opening = useRef(false);
  const [openingPanel, setOpeningPanel] = useState(false);
  const [openingError, setOpeningError] = useState(false);
  const openPanel = async () => {
    if (opening.current) return;
    opening.current = true; setOpeningPanel(true); setOpeningError(false);
    try { await qaWindowOpen(); } catch { setOpeningError(true); }
    finally { opening.current = false; setOpeningPanel(false); }
  };
  const { prefs } = useHotkeySettings();
  if (!prefs) {
    return (
      <>
        <PageHeader title={t('selectionAsk.title')} />
        <Card>
          <div style={{ fontSize: 12, color: 'var(--ol-ink-4)' }}>{t('common.loading')}</div>
        </Card>
      </>
    );
  }

  const recordHotkeyLabel = formatComboLabel(prefs.dictationHotkey);
  const enabled = !!prefs.qaHotkey?.primary.trim();
  const currentLabel = prefs.qaHotkey ? formatComboLabel(prefs.qaHotkey) : t('shortcutDefaults.unassigned');

  return (
    <>
      <PageHeader title={t('selectionAsk.title')} />

      <Card>
        <div style={{ display: 'grid', gap: 8, justifyItems: 'start' }}>
          <Btn onClick={() => void openPanel()} disabled={openingPanel}>{t('qa.openButton')}</Btn>
          <p style={{ margin: 0, fontSize: 12, lineHeight: 1.6, color: 'var(--ol-ink-3)' }}>{t('qa.simpleHowto')}</p>
          <QaPreparation preparation={preparation} />
          {openingError && <span role="alert" style={{ color: 'var(--ol-err)', fontSize: 12 }}>{t('qa.actionFailed')}</span>}
        </div>
      </Card>

      <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
        <Card>
          <div style={{ fontSize: 13, fontWeight: 600, marginBottom: 10 }}>{t('selectionAsk.howto.title')}</div>
          <ol style={{ margin: 0, paddingLeft: 18, fontSize: 12.5, color: 'var(--ol-ink-2)', lineHeight: 1.7 }}>
            <li>{enabled ? t('selectionAsk.howto.step1', { hotkey: currentLabel }) : t('shortcutDefaults.qaStartUnbound')}</li>
            <li>{t('selectionAsk.howto.step2')}</li>
            <li>{prefs.dictationHotkey.primary.trim() ? t('selectionAsk.howto.step3', { recordHotkey: recordHotkeyLabel }) : t('shortcutDefaults.qaFinishUnbound')}</li>
          </ol>
        </Card>
      </div>
    </>
  );
}
