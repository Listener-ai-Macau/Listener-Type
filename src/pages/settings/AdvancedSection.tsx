import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { isTauri } from '../../lib/ipc';
import { useHotkeySettings } from '../../state/HotkeySettingsContext';
import { Card, Collapsible } from '../_atoms';
import { LanguageSection } from './LanguageSection';
import { PermissionsSection } from './PermissionsSection';
import { SettingRow, Toggle } from './shared';

// The operating system owns launch-at-login state.
async function autostartIsEnabled(): Promise<boolean> {
  const { invoke } = await import('@tauri-apps/api/core');
  return invoke<boolean>('plugin:autostart|is_enabled');
}
async function autostartEnable(): Promise<void> {
  const { invoke } = await import('@tauri-apps/api/core');
  await invoke('plugin:autostart|enable');
}
async function autostartDisable(): Promise<void> {
  const { invoke } = await import('@tauri-apps/api/core');
  await invoke('plugin:autostart|disable');
}

function AutostartRow() {
  const { t } = useTranslation();
  const [enabled, setEnabled] = useState(false);
  const [loaded, setLoaded] = useState(false);
  // 切 plist / 注册表失败时给用户看的错误。null = 没有失败/上次操作已成功。
  // 不渲染等于把失败吞掉 —— Windows 写 HKCU\Run 被组策略拦、macOS 写
  // LaunchAgent plist 权限不够 都是真实可能。issue #194。
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!isTauri) {
      setLoaded(true);
      return;
    }
    let cancelled = false;
    autostartIsEnabled()
      .then((v: boolean) => {
        if (!cancelled) {
          setEnabled(v);
          setLoaded(true);
        }
      })
      .catch((err: unknown) => {
        console.error('[autostart] isEnabled failed', err);
        if (!cancelled) setLoaded(true);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const onToggle = async (next: boolean) => {
    setEnabled(next);
    setError(null);
    try {
      if (!isTauri) return;
      if (next) await autostartEnable();
      else await autostartDisable();
    } catch (err) {
      console.error('[autostart] toggle failed', err);
      setEnabled(!next);
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <SettingRow
      label={t('settings.recording.startupAtBoot')}
      desc={t('settings.recording.startupAtBootDesc')}
    >
      <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
        {loaded ? <Toggle on={enabled} onToggle={onToggle} /> : null}
        {error && (
          <div style={{ fontSize: 11, color: 'var(--ol-err)', marginTop: 4, lineHeight: 1.5 }}>
            {t('settings.recording.startupAtBootError', { message: error })}
          </div>
        )}
      </div>
    </SettingRow>
  );
}

function StartupSettings() {
  const { t } = useTranslation();
  const { prefs, capability, updatePrefs } = useHotkeySettings();
  return (
    <Card>
      <h3 style={{ fontSize: 13, fontWeight: 600, margin: '0 0 4px' }}>
        {t('settings.recording.startupGroupTitle')}
      </h3>
      <AutostartRow />
      {prefs && (
        <>
          <SettingRow
            label={t('settings.recording.startMinimizedLabel')}
            desc={t('settings.recording.startMinimizedDesc')}
          >
            <Toggle
              on={prefs.startMinimized}
              onToggle={startMinimized => updatePrefs(current => ({ ...current, startMinimized }))}
            />
          </SettingRow>
          <SettingRow
            label={t('settings.recording.autoUpdateCheckLabel')}
            desc={t('settings.recording.autoUpdateCheckDesc')}
          >
            <Toggle
              on={prefs.autoUpdateCheck}
              onToggle={autoUpdateCheck => updatePrefs(current => ({ ...current, autoUpdateCheck }))}
            />
          </SettingRow>
        </>
      )}
      {capability?.statusHint && (
        <div style={{ marginTop: 6, fontSize: 11.5, color: 'var(--ol-ink-4)', lineHeight: 1.5 }}>
          {t(`settingsFeedback.${capability.adapter}`, { defaultValue: capability.statusHint })}
        </div>
      )}
    </Card>
  );
}

export function AdvancedSection({ showPermissionsInitially }: { showPermissionsInitially: boolean }) {
  const { t } = useTranslation();
  return (
    <>
      <StartupSettings />
      <div data-advanced-section="language"><LanguageSection /></div>
      <div data-advanced-section="permissions">
        <Collapsible title={t('settings.permissions.title')} defaultOpen={showPermissionsInitially} deferMount>
          <PermissionsSection />
        </Collapsible>
      </div>
    </>
  );
}
