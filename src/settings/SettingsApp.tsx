import { useEffect, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Eye, EyeOff, Sparkles } from "lucide-react";
import { API_PRESETS, DEFAULT_SETTINGS, type AppSettings } from "../lib/types";

export default function SettingsApp() {
  const [settings, setSettings] = useState<AppSettings>(DEFAULT_SETTINGS);
  const [showKey, setShowKey] = useState(false);
  const [status, setStatus] = useState<string>("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void invoke<AppSettings>("get_settings").then(setSettings);
  }, []);

  const update = <K extends keyof AppSettings>(key: K, value: AppSettings[K]) => {
    setSettings((prev) => ({ ...prev, [key]: value }));
  };

  const save = async () => {
    setBusy(true);
    try {
      await invoke("save_settings", { settings });
      setStatus("已保存");
    } catch (err) {
      setStatus(String(err));
    } finally {
      setBusy(false);
    }
  };

  const clearCache = async () => {
    setBusy(true);
    try {
      await invoke("clear_cache");
      setStatus("已清除缓存");
    } catch (err) {
      setStatus(String(err));
    } finally {
      setBusy(false);
    }
  };

  const test = async () => {
    setBusy(true);
    setStatus("正在测试连接…");
    try {
      const msg = await invoke<string>("test_connection", { settings });
      setStatus(msg);
    } catch (err) {
      setStatus(`失败：${String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="min-h-screen bg-[#0e0f14] px-7 py-6 text-[#f4f4f7]">
      <header className="mb-6 flex items-center gap-3">
        <div className="flex h-10 w-10 items-center justify-center rounded-2xl bg-[#7c9cff]/16 text-[#b9c8ff]">
          <Sparkles size={18} />
        </div>
        <div>
          <h1 className="text-[18px] font-semibold tracking-tight">悬浮翻译</h1>
          <p className="text-[12px] text-[#a8a8b3]">
            常见词走本地词典。句子翻译会记在本机，相同内容不再请求。
          </p>
        </div>
      </header>

      <section className="glass-card mb-4 rounded-2xl p-4">
        <h2 className="mb-3 text-[13px] font-medium text-[#c9c9d4]">AI 接口</h2>
        <label className="mb-3 block text-[12px] text-[#a8a8b3]">
          预设
          <select
            className="mt-1 w-full rounded-xl border border-white/10 bg-white/5 px-3 py-2 text-[13px] outline-none"
            value={
              API_PRESETS.find(
                (p) => p.url === settings.apiBaseUrl && p.model === settings.model,
              )?.id ?? "custom"
            }
            onChange={(e) => {
              const preset = API_PRESETS.find((p) => p.id === e.target.value);
              if (!preset || preset.id === "custom") return;
              setSettings((prev) => ({
                ...prev,
                apiBaseUrl: preset.url,
                model: preset.model,
              }));
            }}
          >
            {API_PRESETS.map((p) => (
              <option key={p.id} value={p.id} className="bg-[#1b1c24]">
                {p.label}
              </option>
            ))}
          </select>
        </label>
        <Field label="Base URL">
          <input
            value={settings.apiBaseUrl}
            onChange={(e) => update("apiBaseUrl", e.target.value)}
            placeholder="https://api.deepseek.com"
            className="field-input"
          />
        </Field>
        <Field label="API Key">
          <div className="relative">
            <input
              type={showKey ? "text" : "password"}
              value={settings.apiKey}
              onChange={(e) => update("apiKey", e.target.value)}
              placeholder="sk-..."
              className="field-input pr-10"
            />
            <button
              type="button"
              className="absolute top-1/2 right-2 -translate-y-1/2 p-1 text-[#a8a8b3]"
              onClick={() => setShowKey((v) => !v)}
            >
              {showKey ? <EyeOff size={14} /> : <Eye size={14} />}
            </button>
          </div>
        </Field>
        <Field label="模型">
          <input
            value={settings.model}
            onChange={(e) => update("model", e.target.value)}
            className="field-input"
          />
        </Field>
      </section>

      <section className="glass-card mb-4 rounded-2xl p-4">
        <h2 className="mb-3 text-[13px] font-medium text-[#c9c9d4]">行为</h2>
        <Toggle
          label="悬停单词查词典"
          checked={settings.hoverEnabled}
          onChange={(v) => update("hoverEnabled", v)}
        />
        <Toggle
          label="划选文字翻译"
          checked={settings.selectionEnabled}
          onChange={(v) => update("selectionEnabled", v)}
        />
        <Toggle
          label="极简模式"
          hint="气泡只留一行译文，不显示英文"
          checked={settings.minimalMode}
          onChange={(v) => update("minimalMode", v)}
        />
        <Field label={`悬停延迟 ${settings.hoverDelayMs} ms`}>
          <input
            type="range"
            min={200}
            max={1000}
            step={50}
            value={settings.hoverDelayMs}
            onChange={(e) => update("hoverDelayMs", Number(e.target.value))}
            className="mt-2 w-full accent-[#7c9cff]"
          />
        </Field>
        <Field label="气泡主题">
          <select
            className="field-input"
            value={settings.theme}
            onChange={(e) => update("theme", e.target.value as AppSettings["theme"])}
          >
            <option value="dark" className="bg-[#1b1c24]">
              深色玻璃
            </option>
            <option value="light" className="bg-[#1b1c24]">
              浅色卡片
            </option>
          </select>
        </Field>
      </section>

      <div className="flex items-center gap-2">
        <button
          type="button"
          disabled={busy}
          onClick={() => void save()}
          className="rounded-xl bg-[#7c9cff] px-4 py-2 text-[13px] font-medium text-[#0e0f14] disabled:opacity-60"
        >
          保存
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void test()}
          className="rounded-xl border border-white/12 px-4 py-2 text-[13px] text-[#d7d7e0] disabled:opacity-60"
        >
          测试连接
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void clearCache()}
          className="rounded-xl border border-white/12 px-4 py-2 text-[13px] text-[#d7d7e0] disabled:opacity-60"
        >
          清除缓存
        </button>
        {status && <span className="text-[12px] text-[#a8a8b3]">{status}</span>}
      </div>

      <style>{`
        .field-input {
          margin-top: 4px;
          width: 100%;
          border-radius: 12px;
          border: 1px solid rgba(255,255,255,.1);
          background: rgba(255,255,255,.05);
          padding: 8px 12px;
          font-size: 13px;
          color: #f4f4f7;
          outline: none;
        }
        .field-input:focus {
          border-color: rgba(124,156,255,.5);
        }
      `}</style>
    </div>
  );
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="mb-3 block text-[12px] text-[#a8a8b3]">
      {label}
      {children}
    </label>
  );
}

function Toggle({
  label,
  hint,
  checked,
  onChange,
}: {
  label: string;
  hint?: string;
  checked: boolean;
  onChange: (v: boolean) => void;
}) {
  return (
    <label className="mb-3 flex items-center justify-between gap-4 text-[13px] text-[#e8e8ee]">
      <span>
        {label}
        {hint && <span className="mt-0.5 block text-[12px] text-[#a8a8b3]">{hint}</span>}
      </span>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        onClick={() => onChange(!checked)}
        className={`h-6 w-10 shrink-0 rounded-full transition-colors ${checked ? "bg-[#7c9cff]" : "bg-white/12"}`}
      >
        <span
          className={`block h-5 w-5 translate-x-[2px] rounded-full bg-white transition-transform ${checked ? "translate-x-[18px]" : ""}`}
        />
      </button>
    </label>
  );
}
