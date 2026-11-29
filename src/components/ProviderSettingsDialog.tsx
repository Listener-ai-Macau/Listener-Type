import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LocalAsr } from '../pages/LocalAsr';
import { ProvidersSection } from '../pages/settings/ProvidersSection';
import { Btn } from '../pages/_atoms';
import { providerWriteRevision, waitForProviderWrites } from '../lib/providerWriteBarrier';
import './StyleTextTrial.css';

/** A sibling modal: configuring a service never replaces its originating work. */
export function ProviderSettingsDialog({ kind, onClose, overview = false, startWithLocalAsr = false }: {
  kind: 'text' | 'speech';
  onClose: () => void;
  overview?: boolean;
  startWithLocalAsr?: boolean;
}) {
  const { t } = useTranslation();
  const [localAsr, setLocalAsr] = useState(startWithLocalAsr);
  const title = t(localAsr ? 'settings.sections.localAsr' : kind === 'text'
    ? 'style.trial.providers' : overview ? 'settings.providers.asrTitle' : 'audioFile.settings');
  const copy = kind === 'text' ? 'style.trial' : 'audioFile';
  const dialog = useRef<HTMLDialogElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const closing = useRef(false);
  const openedAt = useRef(providerWriteRevision());
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const element = dialog.current;
    opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    element?.showModal();
    return () => element?.close();
  }, []);
  const finishClose = () => {
    dialog.current?.close();
    if (opener.current?.isConnected) opener.current.focus({ preventScroll: true });
    onClose();
  };
  const close = async () => {
    if (closing.current) return;
    closing.current = true;
    // Escape needs the same blur flush as clicking Close, before unmount cancels debounce.
    const active = document.activeElement;
    if (active instanceof HTMLElement && dialog.current?.contains(active)) active.blur();
    setSaving(true); setFailed(false);
    const saved = await waitForProviderWrites(openedAt.current);
    if (saved) { finishClose(); return; }
    closing.current = false; setSaving(false); setFailed(true);
  };
  return <dialog ref={dialog} className="ol-style-trial" aria-label={title}
    style={overview ? { maxWidth: 720, height: 'auto', margin: 'auto' } : undefined}
    onCancel={event => { event.preventDefault(); void close(); }}>
    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 16 }}>
      <h2>{title}</h2>
      <Btn variant="ghost" disabled={saving} onClick={() => void close()}>{t(saving ? 'common.saving'
        : overview ? 'common.close' : kind === 'text' ? 'guidedSetup.backToText' : 'guidedSetup.backToAudio')}</Btn>
    </div>
    {!overview && <p className="ol-style-trial-hint">{t(`${copy}.setupReturn`)}</p>}
    <fieldset disabled={saving} style={{ border: 0, padding: '0 4px 12px 0', margin: 0, minWidth: 0, minHeight: 0, overflowY: 'auto' }}>
      {localAsr ? (
        <>
          <Btn variant="ghost" size="sm" icon="chevLeft" style={{ marginBottom: 12 }} onClick={() => setLocalAsr(false)}>
            {t('settings.providers.asrTitle')}
          </Btn>
          <LocalAsr />
        </>
      ) : (
        <ProvidersSection prioritizeTextService={kind === 'text'} textOnly={kind === 'text'}
          speechOnly={kind === 'speech'} onOpenLocalAsr={overview ? () => setLocalAsr(true) : undefined} />
      )}
    </fieldset>
    {failed && <div role="alert"><p>{t(`${copy}.setupSaveFailed`)}</p>
      <Btn variant="ghost" onClick={finishClose}>{t(`${copy}.setupCloseAnyway`)}</Btn>
    </div>}
  </dialog>;
}
