import { isWindowsLocalAsrModel, WINDOWS_LOCAL_ASR_MODELS } from './shared';
// 高级设置：录音输出设置入口 / 本地 ASR 模型启用与禁用。
// 拆出自 Settings.tsx，逻辑零改动；i18n key 全部保持 `settings.advanced.*`。

import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LocalAsr } from '../LocalAsr';
import { detectOS } from '../../components/WindowChrome';
import { setActiveAsrProvider } from '../../lib/ipc';
import { useHotkeySettings } from '../../state/HotkeySettingsContext';
import { Btn, Card } from '../_atoms';
import { SettingRow, Toggle, type AsrPresetId } from './shared';

export function AdvancedSection({ onOpenRecording }: { onOpenRecording?: () => void }) {
  const { t } = useTranslation();
  const { prefs, updatePrefs } = useHotkeySettings();
  const os = detectOS();
  const isMac = os === 'mac';
  const isWin = os === 'win';
  const platformSupported = isMac || isWin;
  const switchSeqRef = useRef(0);
  const [busy, setBusy] = useState(false);
  const [switchError, setSwitchError] = useState<string | null>(null);
  // 待确认的启用目标。!== null 时中央 modal 弹出 + 背景模糊；用户点确认 → 真切；
  // 点取消 → 回到 null。一次只允许一个 modal。
  const [pendingTarget, setPendingTarget] = useState<AsrPresetId | null>(null);

  const activeAsrProvider = (prefs?.activeAsrProvider ?? 'volcengine') as AsrPresetId;
  const isOnLocalQwen3 = activeAsrProvider === 'local-qwen3';
  const isOnCompanion = isWindowsLocalAsrModel(activeAsrProvider);
  const isOnAnyLocal = isOnLocalQwen3 || isOnCompanion;

  const requestEnable = (target: AsrPresetId) => {
    setPendingTarget(target);
  };

  const performSwitch = async (target: AsrPresetId) => {
    setBusy(true);
    setSwitchError(null);
    const seq = ++switchSeqRef.current;
    try {
      await setActiveAsrProvider(target, prefs?.activeAsrProvider);
      if (seq !== switchSeqRef.current) return;
      if (prefs) {
        await updatePrefs(current => ({ ...current, activeAsrProvider: target }));
      }
    } catch (error) {
      if (seq === switchSeqRef.current) setSwitchError(error instanceof Error ? error.message : String(error));
    } finally {
      if (seq === switchSeqRef.current) {
        setBusy(false);
        setPendingTarget(null);
      }
    }
  };

  const pendingNameKey =
    pendingTarget === 'local-qwen3' ? 'asrLocalQwen3'
    : WINDOWS_LOCAL_ASR_MODELS.find(model => model.id === pendingTarget)?.labelKey;

  return (
    <>
      {switchError && <div role="alert" style={{ color: 'var(--ol-err)', fontSize: 12, lineHeight: 1.5 }}>{switchError}</div>}
      {/* ─── 屏幕中央确认 modal（背景模糊） ─────────────────────────────
          点击遮罩或取消按钮关闭；切换中（busy）禁止任何关闭路径以免半切失败。 */}
      {pendingTarget && pendingNameKey && (
        <div
          role="dialog"
          aria-modal="true"
          style={{
            position: 'fixed',
            inset: 0,
            background: 'rgba(0, 0, 0, 0.32)',
            backdropFilter: 'blur(8px)',
            WebkitBackdropFilter: 'blur(8px)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            zIndex: 1000,
            padding: 16,
          }}
          onClick={(e) => {
            if (e.target === e.currentTarget && !busy) setPendingTarget(null);
          }}>
          <Card
            style={{
              background: 'rgba(255, 188, 60, 0.12)',
              border: '1px solid rgba(220, 110, 0, 0.55)',
              maxWidth: 360,
              width: '100%',
            }}>
            <div style={{ fontSize: 13, fontWeight: 600, color: '#A04500', marginBottom: 6 }}>
              ⚠️ {t('settings.advanced.confirmEnableLocalTitle')}
            </div>
            <div style={{ fontSize: 12.5, color: 'var(--ol-ink-2)', lineHeight: 1.6, marginBottom: 10 }}>
              {t('settings.advanced.confirmEnableLocalBody', {
                target: t(`settings.providers.presets.${pendingNameKey}`),
              })}
            </div>
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
              <Btn variant="ghost" size="sm" disabled={busy} onClick={() => setPendingTarget(null)}>
                {t('common.cancel')}
              </Btn>
              <Btn
                variant="primary"
                size="sm"
                disabled={busy}
                onClick={() => void performSwitch(pendingTarget)}>
                {t('settings.advanced.confirm')}
              </Btn>
            </div>
          </Card>
        </div>
      )}

      <Card>
        <div style={{ fontSize: 13, fontWeight: 600 }}>{t('settingsOrganization.outputMoved')}</div>
        <div style={{ fontSize: 11.5, color: 'var(--ol-ink-4)', margin: '6px 0 10px', lineHeight: 1.5 }}>{t('settingsOrganization.outputMovedDesc')}</div>
        <Btn variant="soft" size="sm" onClick={onOpenRecording}>{t('settingsOrganization.openRecording')}</Btn>
      </Card>

      <Card>
        {/* 标题 + 右上角 inline 警告小字（替换原琥珀大警告条）。 */}
        <div style={{ display: 'flex', alignItems: 'flex-start', justifyContent: 'space-between', gap: 12, marginBottom: 14 }}>
          <div style={{ minWidth: 0 }}>
            <div style={{ fontSize: 13, fontWeight: 600 }}>{t('settings.advanced.localAsrTitle')}</div>
            <div style={{ fontSize: 11.5, color: 'var(--ol-ink-4)', marginTop: 2 }}>
              {t('settings.advanced.localAsrDesc')}
            </div>
          </div>
          <div style={{
            fontSize: 11,
            color: '#A04500',
            fontWeight: 500,
            lineHeight: 1.4,
            textAlign: 'right',
            flexShrink: 0,
            maxWidth: '52%',
            paddingTop: 2,
          }}>
            ⚠️ {t('settings.advanced.localAsrWarningShort')}
          </div>
        </div>

        {!platformSupported ? (
          <div style={{ fontSize: 12.5, color: 'var(--ol-ink-3)', lineHeight: 1.6, padding: '8px 0' }}>
            {t('settings.advanced.platformNotSupported')}
          </div>
        ) : (
          <>
            {/* Only show the engine supported on this platform. A stale engine
                selected on another platform still has the disable action below. */}
            {isMac && <SettingRow
              label={t('settings.providers.presets.asrLocalQwen3')}
              desc={isMac ? t('settings.advanced.qwen3Desc') : t('settings.advanced.notSupportedHere')}>
              <div style={{ display: 'flex', justifyContent: 'flex-end', width: '100%' }}>
                <Toggle
                  on={isMac && isOnLocalQwen3}
                  disabled={!isMac || busy || pendingTarget !== null}
                  onToggle={isMac && !busy && pendingTarget === null ? (next) => {
                    if (next) requestEnable('local-qwen3');
                    else void performSwitch('volcengine');
                  } : undefined}
                />
              </div>
            </SettingRow>}

            {isWin && WINDOWS_LOCAL_ASR_MODELS.map(model => (
              <SettingRow
                key={model.id}
                label={t('settings.providers.presets.' + model.labelKey)}
                desc={t('localAsr.' + model.descriptionKey)}>
                <div style={{ display: 'flex', justifyContent: 'flex-end', width: '100%' }}>
                  <Toggle
                    on={activeAsrProvider === model.id}
                    disabled={busy || pendingTarget !== null}
                    onToggle={!busy && pendingTarget === null ? (next) => {
                      if (next) requestEnable(model.id);
                      else void performSwitch('volcengine');
                    } : undefined}
                  />
                </div>
              </SettingRow>
            ))}

          </>
        )}

        {/* 「禁用本地 ASR」逃生入口——只在行内 Toggle 关不掉的场景露出：
            - Linux / 不支持平台：根本没有任何引擎行
            - 跨平台异常（macOS profile 同步到 Paraformer / Windows profile 同步到 qwen3）：
              本机引擎 Toggle 是 off，关不动异常 active 的对方引擎
            否则平台本机 Toggle 自身就能 off → 关停，重复 disable 行徒增视觉。 */}
        {isOnAnyLocal && !((isMac && isOnLocalQwen3) || (isWin && isOnCompanion)) && (
          <SettingRow
            label={t('settings.advanced.disableLocalLabel')}
            desc={t('settings.advanced.disableLocalDesc')}>
            <div style={{ display: 'flex', justifyContent: 'flex-end', width: '100%' }}>
              <Btn
                variant="primary"
                size="sm"
                disabled={busy || pendingTarget !== null}
                onClick={() => void performSwitch('volcengine')}>
                {t('settings.advanced.disable')}
              </Btn>
            </div>
          </SettingRow>
        )}
      </Card>

      {/* 模型管理 UI（镜像源 / 模型列表 / 下载 / 删除 / 设为默认 / Paraformer）
          inline 渲染——「模型设置」独立页已删，这里是唯一入口。 */}
      {platformSupported && <LocalAsr />}
    </>
  );
}
