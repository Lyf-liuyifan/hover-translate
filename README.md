# 悬浮翻译

Windows 桌面悬浮气泡：鼠标悬停英文单词会先查本地英汉词典。词典里没有的词，以及划选的句子，才调用 AI。结果写在本机，相同内容不会再次请求。

## 准备

- Node.js 18+
- Rust（stable）
- WebView2（Windows 10/11 一般已自带）
- 任意 OpenAI 兼容 Key（DeepSeek / 通义 / OpenAI / 本地 Ollama）

## 开发

```bash
npm install
npm run tauri dev
```

第一次启动会打开设置窗。填写：

- Base URL，例如 `https://api.deepseek.com`
- API Key
- 模型名，例如 `deepseek-chat`

保存后即可在记事本、浏览器里悬停或划词试用。

## 限制

悬停取词依赖 Windows UI Automation。记事本、Office、多数浏览器可用；游戏和部分自绘界面拿不到词。划词在 UIA 失败时会短暂模拟 `Ctrl+C` 读取选区。

## 许可

本项目代码采用 [MIT](LICENSE) 许可。

内置词典 `ecdict.tsv.gz` 是 [ECDICT](https://github.com/skywind3000/ECDICT) 的精简子集，同样为 MIT，声明见 `src-tauri/assets/ECDICT-LICENSE.txt`。
