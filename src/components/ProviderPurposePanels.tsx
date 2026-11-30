import { useEffect, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { SelectLite } from './ui/SelectLite';

type ProviderPurpose = 'speech' | 'text';

/** Changing the visible purpose keeps both credential forms mounted. */
export function ProviderPurposePanels({ speech, text, prioritizeText, textOnly, speechOnly }: {
  speech: ReactNode;
  text: ReactNode;
  prioritizeText: boolean;
  textOnly: boolean;
  speechOnly: boolean;
}) {
  const { t } = useTranslation();
  const [purpose, setPurpose] = useState<ProviderPurpose>(prioritizeText ? 'text' : 'speech');
  useEffect(() => { setPurpose(prioritizeText ? 'text' : 'speech'); }, [prioritizeText]);
  if (textOnly) return <>{text}</>;
  if (speechOnly) return <>{speech}</>;
  const speechLabel = t('guidedSetup.speechPurpose');
  const textLabel = t('guidedSetup.textPurpose');
  return <>
    <div data-provider-purpose>
      <SelectLite
        ariaLabel={t('guidedSetup.servicePurpose')}
        value={purpose}
        options={[
          { value: 'speech', label: speechLabel },
          { value: 'text', label: textLabel },
        ]}
        onChange={value => setPurpose(value as ProviderPurpose)}
        style={{ width: '100%', maxWidth: 220, minWidth: 0 }}
      />
    </div>
    <p className="ol-style-trial-hint" style={{ margin: 0 }}>{t(`guidedSetup.${purpose}Hint`)}</p>
    <div role="region" aria-label={speechLabel}
      hidden={purpose !== 'speech'} data-provider-panel="speech">{speech}</div>
    <div role="region" aria-label={textLabel}
      hidden={purpose !== 'text'} data-provider-panel="text">{text}</div>
  </>;
}
