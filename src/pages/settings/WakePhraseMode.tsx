import { useTranslation } from 'react-i18next';
import { inputStyle } from './shared';

export function normalizeWakePhraseInput(text: string) {
  return text.trim().replace(/\s+/g, ' ').replace(/(?<=\p{Script=Han}) | (?=\p{Script=Han})/gu, '');
}

export function WakePhraseMode({ multilingual, disabled, onChange }: {
  multilingual: boolean;
  disabled: boolean;
  onChange: (multilingual: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <select
      value={multilingual ? 'multilingual' : 'mandarin'}
      aria-label={t('settings.recording.wakePhraseMode')}
      disabled={disabled}
      style={inputStyle}
      onChange={event => onChange(event.target.value === 'multilingual')}
    >
      <option value="mandarin">{t('settings.recording.wakePhraseMandarin')}</option>
      <option value="multilingual">{t('settings.recording.wakePhraseMultilingual')}</option>
    </select>
  );
}
