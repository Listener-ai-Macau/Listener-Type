import { SelectLite } from './ui/SelectLite';
import { useTranslation } from 'react-i18next';

export type TextWorkspaceTaskId = 'text' | 'draft' | 'translate';
export interface TextWorkspaceTaskControl {
  task: TextWorkspaceTaskId;
  draftFormat: 'body' | 'email';
  pending: boolean;
  error: string;
  onChoose: (task: TextWorkspaceTaskId) => void;
  onDraftFormatChange: (format: 'body' | 'email') => void;
}

export function TextWorkspaceTask({ control, disabled }: {
  control: TextWorkspaceTaskControl;
  disabled: boolean;
}) {
  const { t } = useTranslation();
  return <div data-workspace-task>
    <div className="ol-style-trial-options">
      <label className="ol-style-trial-picker">
        <span>{t('simpleTextWorkflow.task')}</span>
        <SelectLite ariaLabel={t('simpleTextWorkflow.task')} value={control.task}
          disabled={disabled || control.pending}
          onChange={value => control.onChoose(value as TextWorkspaceTaskId)}
          options={[
            { value: 'text', label: t('simpleTextWorkflow.refine') },
            { value: 'draft', label: t('simpleTextWorkflow.draft') },
            { value: 'translate', label: t('simpleTextWorkflow.translate') },
          ]} />
      </label>
      {control.task === 'draft' && <label className="ol-style-trial-picker">
        <span>{t('simpleTextWorkflow.draftFormat')}</span>
        <SelectLite ariaLabel={t('simpleTextWorkflow.draftFormat')} value={control.draftFormat}
          disabled={disabled || control.pending}
          onChange={value => control.onDraftFormatChange(value as 'body' | 'email')}
          options={[
            { value: 'body', label: t('simpleTextWorkflow.messageBody') },
            { value: 'email', label: t('simpleTextWorkflow.email') },
          ]} />
      </label>}
    </div>
    {control.pending && <p role="status" className="ol-style-trial-hint">{t('textWorkspace.preparing')}</p>}
    {control.error && <p role="alert" className="ol-style-trial-hint">{control.error}</p>}
  </div>;
}
