import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { AnimatePresence, motion } from "framer-motion";
import { Copy, Pin, PinOff } from "lucide-react";
import type { BubblePayload, DictResult } from "../lib/types";

const EMPTY: BubblePayload = {
  kind: "hidden",
  status: "loading",
  source: "",
  pinned: false,
  theme: "dark",
  minimal: false,
};

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

function previewState(): BubblePayload | null {
  const preview = new URLSearchParams(window.location.search).get("preview");
  if (preview === "hover") {
    return {
      kind: "hover",
      status: "ready",
      source: "serendipity",
      dict: {
        word: "serendipity",
        ipa: "ˌserənˈdɪpɪti",
        pos: ["n."],
        senses: ["意外发现珍宝的本领", "机缘巧合；意外之喜"],
        example: "They found the cafe by serendipity. / 他们机缘巧合发现了这家咖啡馆。",
      },
      pinned: false,
      theme: "dark",
      minimal: false,
    };
  }
  if (preview === "minimal" || preview === "minimal-hover") {
    return {
      kind: preview === "minimal-hover" ? "hover" : "selection",
      status: "ready",
      source: preview === "minimal-hover" ? "serendipity" : "The quick brown fox jumps over the lazy dog.",
      dict:
        preview === "minimal-hover"
          ? {
              word: "serendipity",
              ipa: "ˌserənˈdɪpɪti",
              pos: ["n."],
              senses: ["意外发现珍宝的本领", "机缘巧合；意外之喜"],
              example: "They found the cafe by serendipity. / 他们机缘巧合发现了这家咖啡馆。",
            }
          : undefined,
      translation: preview === "minimal" ? "那只敏捷的棕色狐狸跳过了懒狗。" : undefined,
      pinned: false,
      theme: "dark",
      minimal: true,
    };
  }
  if (preview === "selection") {
    return {
      kind: "selection",
      status: "ready",
      source: "The quick brown fox jumps over the lazy dog.",
      translation: "那只敏捷的棕色狐狸跳过了懒狗。",
      pinned: false,
      theme: "dark",
      minimal: false,
    };
  }
  if (preview === "loading") {
    return {
      kind: "hover",
      status: "loading",
      source: "translate",
      pinned: false,
      theme: "dark",
      minimal: false,
    };
  }
  return null;
}

export default function OverlayApp() {
  const [state, setState] = useState<BubblePayload>(previewState() ?? EMPTY);

  useEffect(() => {
    if (previewState()) {
      document.body.classList.add("overlay-preview");
    }
  }, []);
  const [copied, setCopied] = useState(false);
  const frameRef = useRef<HTMLDivElement>(null);

  const reportSize = useCallback(() => {
    const el = frameRef.current;
    if (!el || state.kind === "hidden" || !inTauri) return;
    // offsetWidth ignores the pop-in scale, so the window is not stuck a few pixels short.
    const width = Math.ceil(el.offsetWidth + 6);
    const height = Math.ceil(el.offsetHeight + 6);
    void invoke("resize_overlay", {
      width,
      height,
      scale: window.devicePixelRatio || 1,
    });
  }, [state.kind]);

  useEffect(() => {
    if (!inTauri) return;
    const unlisten = listen<BubblePayload>("bubble", (event) => {
      setCopied(false);
      setState(event.payload);
    });
    void invoke("overlay_ready");
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, []);

  useEffect(() => {
    reportSize();
  }, [state, reportSize]);

  useEffect(() => {
    const el = frameRef.current;
    if (!el) return;
    const observer = new ResizeObserver(() => reportSize());
    observer.observe(el);
    return () => observer.disconnect();
  }, [reportSize, state.kind]);

  const isLight = state.theme === "light";
  const visible = state.kind !== "hidden";

  return (
    <div
      ref={frameRef}
      className="inline-block p-1"
      onMouseEnter={() => {
        if (inTauri) void invoke("set_hovering_overlay", { hovering: true });
      }}
      onMouseLeave={() => {
        if (inTauri) void invoke("set_hovering_overlay", { hovering: false });
      }}
    >
      <AnimatePresence>
        {visible && (
          <motion.div
            initial={{ opacity: 0, y: 6, scale: 0.97 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 4, scale: 0.98 }}
            transition={{ type: "spring", stiffness: 420, damping: 28 }}
            className={`${isLight ? "light-card text-[#1b1c24]" : "glass-card text-[#f4f4f7]"} ${
              state.minimal ? "w-max max-w-[560px] rounded-xl px-3 py-1.5" : "w-[320px] rounded-2xl px-4 py-3.5"
            }`}
          >
            {state.minimal ? (
              <MinimalLine state={state} isLight={isLight} />
            ) : state.kind === "hover" ? (
              <HoverCard
                state={state}
                isLight={isLight}
                copied={copied}
                onCopy={async () => {
                  const text = state.dict ? hoverCopyText(state.dict) : "";
                  if (!text) return;
                  if (inTauri) {
                    await invoke("copy_text", { text });
                  }
                  setCopied(true);
                  window.setTimeout(() => setCopied(false), 1200);
                }}
              />
            ) : (
              <SelectionCard
                state={state}
                isLight={isLight}
                copied={copied}
                onCopy={async () => {
                  if (inTauri) {
                    await invoke("copy_text", {
                      text: state.translation || state.source,
                    });
                  }
                  setCopied(true);
                  window.setTimeout(() => setCopied(false), 1200);
                }}
                onPin={() => {
                  if (inTauri) void invoke("toggle_pin");
                }}
              />
            )}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}

function MinimalLine({ state, isLight }: { state: BubblePayload; isLight: boolean }) {
  const muted = isLight ? "text-[#6b6d7a]" : "text-[#a8a8b3]";
  if (state.status === "loading") {
    return (
      <div className={`flex items-center gap-2 text-[13px] whitespace-nowrap ${muted}`}>
        <Spinner />
        <span>{state.kind === "hover" ? "查询中" : "翻译中"}</span>
      </div>
    );
  }
  if (state.status === "unconfigured") {
    return <p className={`max-w-[360px] truncate text-[13px] whitespace-nowrap ${muted}`}>请先填写 AI 接口</p>;
  }
  if (state.status === "error") {
    return (
      <p className={`max-w-[360px] truncate text-[13px] whitespace-nowrap ${muted}`}>{state.error || "翻译失败"}</p>
    );
  }
  const text = oneLine(minimalTranslation(state));
  return (
    <p className="max-w-[520px] truncate text-[13.5px] leading-none whitespace-nowrap" title={text}>
      {text || "没有译文"}
    </p>
  );
}

function minimalTranslation(state: BubblePayload): string {
  if (state.kind === "hover") {
    return (state.dict?.senses ?? []).map((sense) => sense.trim()).filter(Boolean).join("；");
  }
  return state.translation ?? "";
}

function oneLine(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

function hoverCopyText(dict: DictResult): string {
  const senses = dict.senses.map((sense) => sense.trim()).filter(Boolean);
  if (senses.length === 0) return dict.word;
  return [dict.word, ...senses].join("\n");
}

function HoverCard({
  state,
  isLight,
  copied,
  onCopy,
}: {
  state: BubblePayload;
  isLight: boolean;
  copied: boolean;
  onCopy: () => void;
}) {
  const muted = isLight ? "text-[#6b6d7a]" : "text-[#a8a8b3]";
  if (state.status === "loading") {
    return (
      <div className="flex min-w-[240px] items-center gap-3 py-1">
        <Spinner />
        <div>
          <div className="text-[15px] font-semibold tracking-wide">{state.source}</div>
          <div className={`text-xs ${muted}`}>正在查询词典…</div>
        </div>
      </div>
    );
  }
  if (state.status === "unconfigured") {
    return <Hint text="本地词典没有这个词，填写 AI 接口后可以查" muted={muted} />;
  }
  if (state.status === "error") {
    return <Hint text={state.error || "查询失败"} muted={muted} />;
  }
  const dict = state.dict;
  if (!dict) return <Hint text="没有释义" muted={muted} />;

  return (
    <div className="w-full">
      <div className="flex items-start justify-between gap-2">
        <div className="flex min-w-0 items-baseline gap-2">
          <div className="text-[20px] font-semibold leading-none tracking-tight">{dict.word}</div>
          {dict.ipa && (
            <span className={`text-[12px] ${muted}`}>/{dict.ipa.replaceAll("/", "")}/</span>
          )}
        </div>
        <IconButton label={copied ? "已复制" : "复制释义"} onClick={onCopy} isLight={isLight}>
          <Copy size={13} />
        </IconButton>
      </div>
      {dict.pos && dict.pos.length > 0 && (
        <div className="mt-2 flex flex-wrap gap-1.5">
          {dict.pos.map((p) => (
            <span key={p} className="pos-chip rounded-full px-2 py-0.5 text-[11px] font-medium">
              {p}
            </span>
          ))}
        </div>
      )}
      <ol className="mt-2.5 space-y-1">
        {dict.senses.slice(0, 3).map((sense, i) => (
          <li key={i} className="flex gap-2 text-[13.5px] leading-relaxed">
            <span className={`${muted} w-4 shrink-0 text-right`}>{i + 1}.</span>
            <span>{sense}</span>
          </li>
        ))}
      </ol>
      {dict.example && (
        <div
          className={`mt-2.5 space-y-0.5 border-t ${isLight ? "border-black/6" : "border-white/8"} pt-2 text-[12px] leading-relaxed break-words ${muted}`}
        >
          {splitExample(dict.example).map((line, i) => (
            <p key={i}>{line}</p>
          ))}
        </div>
      )}
    </div>
  );
}

function SelectionCard({
  state,
  isLight,
  copied,
  onCopy,
  onPin,
}: {
  state: BubblePayload;
  isLight: boolean;
  copied: boolean;
  onCopy: () => void;
  onPin: () => void;
}) {
  const muted = isLight ? "text-[#6b6d7a]" : "text-[#a8a8b3]";
  return (
    <div className="w-full">
      <div className="mb-2 flex items-center justify-between gap-3">
        <div className={`max-w-[240px] truncate text-[11px] ${muted}`}>{state.source}</div>
        <div className="flex items-center gap-1">
          <IconButton label={copied ? "已复制" : "复制"} onClick={onCopy} isLight={isLight}>
            <Copy size={13} />
          </IconButton>
          <IconButton label={state.pinned ? "取消钉住" : "钉住"} onClick={onPin} isLight={isLight}>
            {state.pinned ? <PinOff size={13} /> : <Pin size={13} />}
          </IconButton>
        </div>
      </div>
      {state.status === "loading" && (
        <div className="flex items-center gap-2 py-1 text-[13px]">
          <Spinner />
          <span className={muted}>正在翻译…</span>
        </div>
      )}
      {state.status === "unconfigured" && <Hint text="请先在托盘打开设置，填写 AI 接口" muted={muted} />}
      {state.status === "error" && <Hint text={state.error || "翻译失败"} muted={muted} />}
      {state.status === "ready" && (
        <p className="text-[14.5px] leading-relaxed break-words whitespace-pre-wrap">{state.translation}</p>
      )}
    </div>
  );
}

function splitExample(example: string): string[] {
  const parts = example
    .split(/\s+\/\s+/)
    .map((part) => part.trim())
    .filter((part) => part.length > 0);
  return parts.length > 0 ? parts : [example];
}

function Hint({ text, muted }: { text: string; muted: string }) {
  return <p className={`max-w-[280px] text-[13px] ${muted}`}>{text}</p>;
}

function Spinner() {
  return (
    <span className="inline-block h-3.5 w-3.5 animate-spin rounded-full border-2 border-[#7c9cff]/30 border-t-[#7c9cff]" />
  );
}

function IconButton({
  children,
  onClick,
  label,
  isLight,
}: {
  children: ReactNode;
  onClick: () => void;
  label: string;
  isLight: boolean;
}) {
  return (
    <button
      type="button"
      title={label}
      onClick={onClick}
      className={`shrink-0 rounded-lg p-1.5 ${isLight ? "hover:bg-black/6" : "hover:bg-white/8"} transition-colors`}
    >
      {children}
    </button>
  );
}
