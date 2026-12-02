import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { UserPreferences } from '../lib/types';
import { StyleTextTrial } from '../components/StyleTextTrial';
import { localTranslationQualityForPair } from '../lib/localTranslation';
import { translationTrialPack } from '../lib/translationTrial';
import { useHotkeySettings } from '../state/HotkeySettingsContext';

export function Translation({ onClose }: { onClose: () => void }) {
  const { prefs, loading } = useHotkeySettings();
  if (loading && !prefs) return null;
  return <TranslationWorkspace initialPrefs={prefs} onClose={onClose} />;
}

function TranslationWorkspace({ initialPrefs: prefs, onClose }: {
  initialPrefs: UserPreferences | null;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState('');
  const [target, setTarget] = useState(prefs?.translationTargetLanguage || 'English');
  const source = prefs?.translationSourceLanguage;
  const quality = localTranslationQualityForPair(source ?? '', target, prefs?.localTranslationQuality);

  return <StyleTextTrial
    pack={translationTrialPack(target, t('translation.trialName', { language: target }), t('translation.tryTextHint'))}
    translationTarget={target}
    onTranslationOutputChange={setTarget}
    initialTranslationEngine={prefs?.translationTargetLanguage ? prefs.translationEngine : 'local'}
    initialTranslationSource={source}
    initialTranslationQuality={quality}
    draft={draft}
    onDraftChange={setDraft}
    onClose={onClose}
  />;
}
