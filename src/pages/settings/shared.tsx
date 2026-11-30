// 共享在 Settings 各 section 间的原子（SettingRow / Toggle / inputStyle）。
// AsrPresetId 也放在这里，让 提供商与本地识别 都从一处来源拿。

import { createContext, useContext, type CSSProperties, type ReactNode } from 'react';

const SettingLabelContext = createContext<string | undefined>(undefined);

export function SettingsHeading({ title, description }: { title: string; description?: string }) {
  return (
    <div style={{ minWidth: 0, marginBottom: 8 }}>
      <h3 style={{ margin: 0, fontSize: 13, fontWeight: 600, lineHeight: 1.4 }}>{title}</h3>
      {description && (
        <p style={{ margin: '4px 0 0', fontSize: 11.5, lineHeight: 1.5, color: 'var(--ol-ink-4)' }}>
          {description}
        </p>
      )}
    </div>
  );
}

interface SettingRowProps {
  label: string;
  desc?: string;
  children: ReactNode;
  controlWidth?: number | string;
}

export function SettingRow({ label, desc, children, controlWidth }: SettingRowProps) {
  return (
    <div className="ol-setting-row" style={{ display: 'grid', gridTemplateColumns: 'minmax(120px, 180px) minmax(140px, 1fr)', gap: 16, padding: '14px 0', borderTop: '0.5px solid var(--ol-line-soft)' }}>
      <div style={{ minWidth: 0 }}>
        <div style={{ fontSize: 13, fontWeight: 500, color: 'var(--ol-ink)' }}>{label}</div>
        {desc && <div style={{ fontSize: 11.5, color: 'var(--ol-ink-4)', marginTop: 4, lineHeight: 1.5 }}>{desc}</div>}
      </div>
      <SettingLabelContext.Provider value={label}>
        <div className="ol-setting-row-control" style={{ display: 'flex', alignItems: 'flex-start', minWidth: 0, width: controlWidth ?? 'auto' }}>{children}</div>
      </SettingLabelContext.Provider>
    </div>
  );
}

export function Toggle({ on, onToggle, disabled = false }: { on: boolean; onToggle?: (next: boolean) => void; disabled?: boolean }) {
  const label = useContext(SettingLabelContext);
  return (
    <button
      type="button"
      role="switch"
      aria-label={label}
      aria-checked={on}
      onClick={() => onToggle?.(!on)}
      disabled={disabled}
      style={{
        position: 'relative', width: 32, height: 18, borderRadius: 999, border: 0,
        background: on ? 'var(--ol-blue)' : 'var(--ol-switch-off)',
        cursor: disabled ? 'not-allowed' : 'default',
        opacity: disabled ? 0.55 : 1,
        transition: 'background 0.16s var(--ol-motion-quick)',
      }}
    >
      <span
        style={{
          position: 'absolute', top: 2, left: on ? 16 : 2,
          width: 14, height: 14, borderRadius: 999, background: 'var(--ol-control-active)',
          boxShadow: '0 1px 2px rgba(0,0,0,.25)', transition: 'left .16s var(--ol-motion-spring)',
        }}
      />
    </button>
  );
}

export const inputStyle: CSSProperties = {
  flex: 1, height: 32, padding: '0 10px',
  boxSizing: 'border-box',
  border: '0.5px solid var(--ol-line-strong)',
  borderRadius: 8, fontSize: 12.5,
  fontFamily: 'inherit', outline: 'none',
  background: 'var(--ol-surface-2)',
  color: 'var(--ol-ink)',
  colorScheme: 'light dark',
  width: '100%', maxWidth: 360,
  transition: 'background 0.16s var(--ol-motion-quick), border-color 0.16s var(--ol-motion-quick)',
};

// ASR provider id 集合，跟 Settings.tsx::ASR_PRESETS 一一对应。
// 拆成独立类型供不同的设置入口共用。
export const WINDOWS_LOCAL_ASR_MODELS = [
  { id: 'companion-paraformer-large', labelKey: 'asrCompanionParaformer', descriptionKey: 'paraformerDescription' },
  { id: 'companion-sensevoice', labelKey: 'asrCompanionSenseVoice', descriptionKey: 'senseVoiceDescription' },
] as const;

export type WindowsLocalAsrModelId = typeof WINDOWS_LOCAL_ASR_MODELS[number]['id'];

export function isWindowsLocalAsrModel(provider: string): provider is WindowsLocalAsrModelId {
  return WINDOWS_LOCAL_ASR_MODELS.some(model => model.id === provider);
}

export type AsrPresetId =
  | 'volcengine'
  | 'bailian'
  | 'siliconflow'
  | 'zhipu'
  | 'groq'
  | 'whisper'
  | WindowsLocalAsrModelId
  | 'local-qwen3';
