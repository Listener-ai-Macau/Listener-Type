import { SelectLite } from './ui/SelectLite';
import { useContext, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { deleteLocalDeviceLayout, listLocalDeviceLayouts, nativeDeviceLayoutsAvailable, saveLocalDeviceLayout } from '../lib/ipc';
import { defaultDeviceKeyProfile, layoutActions, layoutAppPages, layoutGestures, writingDeviceKeyProfile } from '../lib/deviceKeyLayouts';
import type { DeviceCustomKeyId, DeviceCustomKeyMapping, DeviceKeyProfile, DeviceKnobRotationAction, DeviceLayout } from '../lib/types';
import { Btn } from '../pages/_atoms';
import './DeviceLayoutsDialog.css';
import { DeviceLayoutPractice } from './DeviceLayoutPractice';
import { DevicePageNavigationContext } from '../state/DevicePageNavigationContext';
import { SavedLayoutPhrases } from './SavedLayoutPhrases';
import { DeviceLayoutMap } from './DeviceLayoutMap';

type Group = typeof layoutGestures[number];
const primaryKeys = ['RightControl','LeftControl','RightShift','LeftShift','RightAlt','LeftAlt', ...'ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789', 'Enter','Tab','Space','Escape','Backspace','Delete','Insert','Home','End','PageUp','PageDown','ArrowUp','ArrowDown','ArrowLeft','ArrowRight', ...Array.from({length:12},(_,i)=>`F${i+1}`)];
const overviewLayoutKey = 'ol.overviewLastDeviceLayout';

export function DeviceLayoutsDialog({ initialProfile, initialKnob, initialPractice = false, initialPhrases = false, rememberSelection = false, incomingText, phraseOrigin = 'trial', returnLabel, onUseLayout, onLeaveForPage, onClose }: {
  initialProfile?: DeviceKeyProfile;
  initialKnob?: DeviceKnobRotationAction;
  initialPractice?: boolean;
  initialPhrases?: boolean;
  rememberSelection?: boolean;
  incomingText?: string;
  phraseOrigin?: 'trial' | 'savedDraft';
  returnLabel?: string;
  onUseLayout?: (layout: DeviceLayout) => void;
  onLeaveForPage?: () => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const openPage = useContext(DevicePageNavigationContext);
  const dialog = useRef<HTMLDialogElement>(null);
  const actionDetails = useRef<HTMLDivElement>(null);
  const actionEditor = useRef<HTMLDivElement>(null);
  const phraseEditor = useRef<HTMLElement>(null);
  const revealActionDetails = useRef(false);
  const alive = useRef(true);
  const initialRestore = useRef(true);
  const touched = useRef(false);
  const [layouts, setLayouts] = useState<DeviceLayout[]>([]);
  const [editing, setEditing] = useState<DeviceLayout | null>(null);
  const [name, setName] = useState('');
  const [profile, setProfile] = useState(() => structuredClone(initialProfile ?? defaultDeviceKeyProfile()));
  const [knob, setKnob] = useState<DeviceKnobRotationAction>(initialKnob ?? 'systemVolume');
  const [key, setKey] = useState<DeviceCustomKeyId>('key1');
  const [group, setGroup] = useState<Group>('deviceCustomKeys');
  const [dirty, setDirty] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [busy, setBusy] = useState(false);
  const [practice, setPractice] = useState(initialPractice);
  const [usePhrases, setUsePhrases] = useState(initialPhrases);
  const [practiceRevision, setPracticeRevision] = useState(0);
  const [phrase, setPhrase] = useState(incomingText ?? '');
  const [useIncomingPhrase, setUseIncomingPhrase] = useState(incomingText !== undefined);
  const phraseMode = incomingText !== undefined && useIncomingPhrase;
  const phraseCheckpoint = useRef(incomingText ?? '');
  const [message, setMessage] = useState('');
  const [confirmation, setConfirmation] = useState<{ text: string; action: () => void } | null>(null);
  useEffect(() => { if (confirmation) dialog.current?.querySelector('.ol-device-layout-confirm')?.scrollIntoView({block:'nearest'}); }, [confirmation]);
  const actionGroup = key === 'knob' ? 'deviceCustomKeys' : group;
  const mapping = profile[actionGroup][key];
  useLayoutEffect(() => {
    if (!revealActionDetails.current) return;
    revealActionDetails.current = false;
    const container = dialog.current;
    const parameters = actionDetails.current;
    const details = phraseMode ? phraseEditor.current : parameters?.offsetHeight ? parameters : actionEditor.current;
    if (!container || !details || !details.offsetHeight) return;
    // Reveal editing only after an explicit action or purpose selection. Scrolling the
    // dialog itself keeps keyboard focus and the rest of the page unchanged.
    const bounds = container.getBoundingClientRect();
    const scale = bounds.height / container.offsetHeight || 1;
    const header = container.querySelector('.ol-device-layout-nav')?.getBoundingClientRect();
    const footer = container.querySelector('.ol-device-layout-footer')?.getBoundingClientRect();
    const top = Math.max(bounds.top, header?.bottom ?? bounds.top) + 12 * scale;
    const bottom = Math.min(bounds.bottom, footer?.top ?? bounds.bottom) - 12 * scale;
    const field = details.getBoundingClientRect();
    if (bottom <= top) return;
    const delta = field.height > bottom - top || field.top < top ? field.top - top
      : field.bottom > bottom ? field.bottom - bottom : 0;
    container.scrollTop += delta / scale;
  }, [mapping.action, phraseMode]);
  const gestureSelect = key !== 'knob' && <label>{t('deviceLayouts.gesture')}<SelectLite ariaLabel={t('deviceLayouts.gesture')} value={group} onChange={value => setGroup(value as Group)}
    options={layoutGestures.map((value, i) => ({
      value, label: t(`settings.deviceKeys.gestures.${['singleClick', 'doubleClick', 'longPress'][i]}`),
    }))} /></label>;
  const remember = (id: string | null) => {
    if (!rememberSelection) return;
    try { if (id) sessionStorage.setItem(overviewLayoutKey, id); else sessionStorage.removeItem(overviewLayoutKey); } catch { /* A session hint must not block editing or saving. */ }
  };
  const markDirty = () => { touched.current = true; setDirty(true); setMessage(''); };
  const errorText = (cause: unknown) => {
    const code = String(cause).replace(/^Error: /, '');
    const known = ['stale','invalid_name','limit','profile_too_large','invalid_file','file_too_large'];
    return known.some(value => code === `device_layout_${value}`) ? t(`deviceLayouts.errors.${code.slice(14)}`) : t('deviceLayouts.failed', { error: code });
  };
  const refresh = async () => {
    setLoading(true); setLoadError('');
    try {
      const value = await listLocalDeviceLayouts();
      if (alive.current) {
        setLayouts(value);
        if (initialRestore.current) {
          initialRestore.current = false;
          let last: string | null = null;
          if (rememberSelection) { try { last = sessionStorage.getItem(overviewLayoutKey); } catch { /* Optional session hint. */ } }
          const previous = value.find(layout => layout.id === last);
          if (previous && !touched.current) reset(previous);
        }
      }
    }
    catch (cause) { if (alive.current) setLoadError(errorText(cause)); }
    finally { if (alive.current) setLoading(false); }
  };
  useEffect(() => {
    alive.current = true;
    void refresh();
    dialog.current?.showModal();
    return () => { alive.current = false; dialog.current?.close(); };
  }, []);
  const attempt = (action: () => void) => dirty
    ? setConfirmation({ text: t('deviceLayouts.unsaved'), action }) : action();
  const leave = (action: () => void) => incomingText !== undefined && phrase !== phraseCheckpoint.current
    ? setConfirmation({ text: t('keyPhrase.unsaved'), action }) : attempt(action);
  const closeAttempt = () => leave(onClose);
  const reset = (value?: DeviceLayout, writing = false) => {
    setEditing(value ?? null); setName(value?.name ?? '');
    setProfile(structuredClone(value?.profile ?? (writing ? writingDeviceKeyProfile() : defaultDeviceKeyProfile())));
    setKnob(value?.knobRotationAction ?? 'systemVolume'); setGroup('deviceCustomKeys');
    setDirty(writing); setMessage(''); setConfirmation(null);
    setPracticeRevision(value => value + 1);
    remember(value?.id ?? null);
  };
  const edit = (value: DeviceCustomKeyMapping) => {
    setProfile(current => ({ ...current, [actionGroup]: { ...current[actionGroup], [key]: value } }));
    markDirty();
  };
  const save = async () => {
    if (busy || loading || loadError || !name.trim()) return;
    setBusy(true); setMessage('');
    try {
      const value = await saveLocalDeviceLayout(editing?.id ?? null, editing?.revision ?? null, name, profile, knob);
      if (!alive.current) return;
      setLayouts(current => [...current.filter(layout => layout.id !== value.id), value]);
      setEditing(value); setProfile(value.profile); setName(value.name); setDirty(false); setConfirmation(null);
      setMessage(t('deviceLayouts.saved'));
      remember(value.id);
    } catch (cause) { if (alive.current) setMessage(errorText(cause)); }
    finally { if (alive.current) setBusy(false); }
  };
  const remove = async (value: DeviceLayout) => {
    setBusy(true); setMessage(''); setConfirmation(null);
    try {
      await deleteLocalDeviceLayout(value.id, value.revision);
      if (!alive.current) return;
      setLayouts(current => current.filter(layout => layout.id !== value.id)); reset();
    } catch (cause) { if (alive.current) setMessage(errorText(cause)); }
    finally { if (alive.current) setBusy(false); }
  };
  return <dialog ref={dialog} className="ol-device-layout-dialog ol-thinscroll" aria-labelledby="device-layout-title"
    onCancel={event => { event.preventDefault(); event.stopPropagation(); if (!busy) closeAttempt(); }}>
    <div className="ol-device-layout-nav">
    <div className="ol-device-layout-heading">
      <h2 id="device-layout-title">{t(usePhrases ? 'savedPhrases.title' : practice ? 'guidedSetup.practiceTitle' : 'deviceLayouts.title')}</h2>
      <Btn size="sm" variant="ghost" disabled={busy} onClick={closeAttempt}>{returnLabel ?? t('common.close')}</Btn>
    </div>
    <div className="ol-device-layout-mode" role="group" aria-label={t('devicePractice.mode')}>
      <button type="button" aria-pressed={!practice && !usePhrases} disabled={busy} onClick={() => { setUsePhrases(false); setPractice(false); }}>{t('guidedSetup.editLayout')}</button>
      <button type="button" aria-pressed={practice && !usePhrases} disabled={busy} onClick={() => { setUsePhrases(false); setPractice(true); }}>{t('devicePractice.practice')}</button>
      <button type="button" aria-pressed={usePhrases} disabled={busy} onClick={() => { setUsePhrases(true); setPractice(false); }}>{t('savedPhrases.title')}</button>
    </div>
    </div>
    <p className="ol-device-layout-hint">{t(usePhrases ? 'savedPhrases.intro' : practice ? 'devicePractice.intro' : 'deviceLayouts.description')}</p>
    {!nativeDeviceLayoutsAvailable && <p role="note" className="ol-device-layout-hint">{t('deviceLayouts.previewOnly')}</p>}
    {confirmation && <div role="alert" className="ol-device-layout-confirm">
      <p>{confirmation.text}</p>
      <Btn size="sm" variant="ghost" onClick={() => setConfirmation(null)}>{t('deviceLayouts.keepEditing')}</Btn>{' '}
      <Btn size="sm" variant="ghost" onClick={confirmation.action}>{t('deviceLayouts.discardContinue')}</Btn>
    </div>}
    <fieldset disabled={busy} className="ol-device-layout-fields">
      <div hidden={practice || usePhrases}>
      <div className="ol-device-layout-toolbar">
        <label>{t('deviceLayouts.library')}
          <SelectLite ariaLabel={t('deviceLayouts.library')} value={editing?.id ?? ''} disabled={loading}
            onChange={id => attempt(() => reset(layouts.find(layout => layout.id === id)))}
            options={[
              { value: '', label: t('deviceLayouts.newLayout') },
              ...layouts.map(layout => ({ value: layout.id, label: layout.name })),
            ]} />
        </label>
        <Btn size="sm" variant="ghost" onClick={() => attempt(() => reset())}>{t('deviceLayouts.newLayout')}</Btn>
        <Btn size="sm" variant="ghost" onClick={() => attempt(() => reset(undefined, true))}>{t('deviceLayouts.writingStarter')}</Btn>
      </div>
      <div className="ol-device-layout-load-status">
        {loading && <p role="status">{t('common.loading')}</p>}
        {loadError && <p role="alert">{loadError}{' '}<Btn size="sm" onClick={() => void refresh()}>{t('common.retry')}</Btn></p>}
      </div>
      <label className="ol-device-layout-name">{t('deviceLayouts.name')}<input aria-label={t('deviceLayouts.name')} maxLength={80} value={name}
        placeholder={t('deviceLayouts.namePlaceholder')} onChange={event => { setName(event.target.value); markDirty(); }} /></label>
      {incomingText !== undefined && <div data-layout-purpose>
        <div role="group" aria-label={t('guidedSetup.layoutPurpose')} className="ol-device-layout-mode">
          <button type="button" aria-pressed={useIncomingPhrase} onClick={() => { if (!useIncomingPhrase) { revealActionDetails.current = true; setUseIncomingPhrase(true); } }}>{t('guidedSetup.useFixedText')}</button>
          <button type="button" aria-pressed={!useIncomingPhrase} onClick={() => { if (useIncomingPhrase) { revealActionDetails.current = true; setUseIncomingPhrase(false); } }}>{t('guidedSetup.otherKeyAction')}</button>
        </div>
        {!useIncomingPhrase && <p className="ol-device-layout-hint">{t('guidedSetup.otherKeyHint')}</p>}
      </div>}
      <p className="ol-device-layout-hint">{t('deviceLayouts.pickKey')}</p>
      <DeviceLayoutMap profile={profile} group={group} selected={key} onSelect={setKey}>
      {phraseMode && <section ref={phraseEditor} className="ol-device-layout-editor" aria-label={t('keyPhrase.title')}>
        {gestureSelect}
        <label>{t('keyPhrase.text')}<textarea aria-label={t('keyPhrase.text')} rows={3} maxLength={2000} value={phrase} onChange={event => setPhrase(event.target.value)} /></label>
        <p className="ol-device-layout-hint">{t(phraseOrigin==='savedDraft'?'textDraft.keyPhraseHint':'keyPhrase.hint')}</p>
        {phrase.length > 2000 && <p role="alert" className="ol-device-layout-hint">{t('keyPhrase.tooLong')}</p>}
        <Btn size="sm" variant="blue" disabled={!phrase.trim() || phrase.length > 2000} onClick={() => { edit({...mapping, action:'pasteTemplate', pasteTemplate:phrase}); phraseCheckpoint.current = phrase; }}>
          {t('keyPhrase.use', {key:key === 'knob' ? t('settings.deviceKeys.knob.title') : t('deviceLayouts.key', {number:key.slice(3)}), gesture:t(`settings.deviceKeys.gestures.${key === 'knob' ? 'singleClick' : ['singleClick','doubleClick','longPress'][layoutGestures.indexOf(group)]}`)})}
        </Btn>
      </section>}
      {!phraseMode && <div className="ol-device-key-options">
      <div ref={actionEditor} className="ol-device-layout-editor">
        <h3>{key === 'knob' ? t('settings.deviceKeys.knob.title') : t('deviceLayouts.key', { number: key.slice(3) })}</h3>
        {gestureSelect}
        <label>{t('deviceLayouts.action')}<SelectLite ariaLabel={t('deviceLayouts.action')} value={mapping.action} onChange={value => {
          const action = value as DeviceCustomKeyMapping['action'];
          revealActionDetails.current = true;
          edit({ ...mapping, action, shortcut: action === 'sendShortcut' ? mapping.shortcut ?? {primary:'F1',modifiers:[]} : mapping.shortcut });
        }}
          options={layoutActions.map(value => ({ value, label: t(`settings.deviceKeys.actions.${value}`) }))} /></label>
        <div ref={actionDetails} className="ol-device-layout-action-details">
        {mapping.action === 'switchStyle' && <p role="note" className="ol-device-layout-hint">{t('keyActionHelp.switchStyle')}</p>}
        {mapping.action === 'pasteTemplate' && <label>{t('deviceLayouts.template')}<textarea rows={3} maxLength={2000} aria-label={t('deviceLayouts.template')} value={mapping.pasteTemplate} onChange={event => edit({...mapping,pasteTemplate:event.target.value})} /></label>}
        {mapping.action === 'openApp' && <label>{t('deviceLayouts.page')}<SelectLite ariaLabel={t('deviceLayouts.page')} value={mapping.appPage} onChange={value => edit({...mapping,appPage:value as DeviceCustomKeyMapping['appPage']})}
          options={layoutAppPages.map(value => ({ value, label: t(`settings.deviceKeys.appPages.${value}`) }))} /></label>}
        {mapping.action === 'openExternalApp' && <label>{t('deviceLayouts.applicationPath')}<input aria-label={t('deviceLayouts.applicationPath')} maxLength={512} value={mapping.externalAppPath} onChange={event => edit({...mapping,externalAppPath:event.target.value})} /></label>}
        {mapping.action === 'sendShortcut' && <>
          <label>{t('deviceLayouts.primaryKey')}<SelectLite ariaLabel={t('deviceLayouts.primaryKey')} value={mapping.shortcut?.primary ?? 'F1'} onChange={value => edit({...mapping,shortcut:{primary:value,modifiers:mapping.shortcut?.modifiers ?? []}})}
            options={primaryKeys.map(value => ({ value, label: value }))} /></label>
          <div className="ol-device-layout-modifiers">{['ctrl','shift','alt','super'].map(modifier => <label key={modifier}><input type="checkbox" checked={mapping.shortcut?.modifiers.includes(modifier) ?? false} onChange={event => edit({...mapping,shortcut:{primary:mapping.shortcut?.primary ?? 'F1',modifiers:event.target.checked ? [...(mapping.shortcut?.modifiers ?? []),modifier] : (mapping.shortcut?.modifiers ?? []).filter(value => value !== modifier)}})} />{modifier === 'super' ? 'Win / Command' : modifier}</label>)}</div>
        </>}
        {key === 'knob' && <>
          <label>{t('settings.deviceKeys.knob.gestures.rotate')}<SelectLite ariaLabel={t('settings.deviceKeys.knob.gestures.rotate')} value={knob} onChange={value => { setKnob(value as DeviceKnobRotationAction); markDirty(); }}
            options={['systemVolume', 'screenBrightness', 'disabled'].map(value => ({
              value, label: t(`settings.deviceKeys.knob.actions.${value}`),
            }))} /></label>
          <p className="ol-device-layout-hint">{t('deviceLayouts.fixedKnob')}</p>
        </>}
        </div>
      </div>
      </div>}
      </DeviceLayoutMap>
      <p className="ol-device-layout-hint">{t('deviceLayouts.requirements')}</p>
      {message && <p role="status">{message}</p>}
      <div className="ol-device-layout-toolbar ol-device-layout-footer">
        <Btn variant="blue" disabled={loading || !!loadError || !name.trim() || !dirty} onClick={() => void save()}>{t(busy ? 'deviceLayouts.saving' : 'deviceLayouts.save')}</Btn>
        {onUseLayout && <Btn variant="ghost" disabled={!editing || dirty} onClick={() => { if (editing) { onUseLayout(editing); onClose(); } }}>{t('deviceLayouts.loadIntoSettings')}</Btn>}
        {editing && <Btn size="sm" variant="ghost" onClick={() => setConfirmation({ text: t('deviceLayouts.deleteConfirm', {name:editing.name}), action: () => void remove(editing) })}>{t('deviceLayouts.delete')}</Btn>}
        {dirty && <span className="ol-device-layout-hint">{t('deviceLayouts.unsavedShort')}</span>}
      </div>
      </div>
      <div hidden={!practice || usePhrases}><DeviceLayoutPractice key={practiceRevision} profile={profile} onInteract={() => { touched.current = true; }} leavingTrial={!!onLeaveForPage}
        onOpenPage={openPage ? page => leave(() => { onClose(); onLeaveForPage?.(); openPage(page); }) : undefined} /></div>
      {usePhrases && <SavedLayoutPhrases layouts={layouts} selectedId={editing?.id ?? null} loading={loading} error={loadError} onBusy={setBusy}
        onSelect={value => { touched.current = true; attempt(() => reset(value)); }} />}
    </fieldset>
  </dialog>;
}
