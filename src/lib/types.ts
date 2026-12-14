export type AppSettings = {
  apiBaseUrl: string;
  apiKey: string;
  model: string;
  hoverEnabled: boolean;
  selectionEnabled: boolean;
  hoverDelayMs: number;
  theme: "dark" | "light";
  minimalMode: boolean;
};

export type DictResult = {
  word: string;
  ipa?: string;
  pos?: string[];
  senses: string[];
  example?: string;
};

export type BubblePayload = {
  kind: "hover" | "selection" | "hidden";
  status: "loading" | "ready" | "error" | "unconfigured";
  source: string;
  dict?: DictResult;
  translation?: string;
  error?: string;
  pinned: boolean;
  theme: "dark" | "light";
  minimal: boolean;
};

export const DEFAULT_SETTINGS: AppSettings = {
  apiBaseUrl: "https://api.deepseek.com",
  apiKey: "",
  model: "deepseek-chat",
  hoverEnabled: true,
  selectionEnabled: true,
  hoverDelayMs: 400,
  theme: "dark",
  minimalMode: false,
};

export const API_PRESETS = [
  { id: "deepseek", label: "DeepSeek", url: "https://api.deepseek.com", model: "deepseek-chat" },
  { id: "openai", label: "OpenAI", url: "https://api.openai.com/v1", model: "gpt-4o-mini" },
  { id: "qwen", label: "通义千问", url: "https://dashscope.aliyuncs.com/compatible-mode/v1", model: "qwen-plus" },
  { id: "ollama", label: "Ollama 本地", url: "http://127.0.0.1:11434/v1", model: "llama3.1" },
  { id: "custom", label: "自定义", url: "", model: "" },
] as const;
