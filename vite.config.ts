import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'
import legacy from '@vitejs/plugin-legacy'
import { readdir, readFile } from 'node:fs/promises'
import { transformUnicodePropertyRegex } from './scripts/lib/transform-unicode-regex.mjs'
import { findMissingColorTwins } from './scripts/lib/postcss-legacy-compat.mjs'
import path from 'node:path'
import { applyPointerLocalEnvToProcess } from './scripts/lib/load-pointer-local-env.mjs'

// Per-machine control-plane defaults (gitignored pointer.local.env).
applyPointerLocalEnvToProcess({ logPrefix: '[vite]' })

const host = process.env.TAURI_DEV_HOST

/** `tauri dev` sets these when it launches Vite via beforeDevCommand. */
const isTauriCli =
  process.env.TAURI_ENV_PLATFORM != null || process.env.TAURI_PLATFORM != null

/**
 * Same-origin `/api` → pointer-server.
 * Default on for web:dev (CORS is off by default on pointer-server).
 * Off during tauri:dev — desktop uses IPC; a leftover browser tab hitting
 * /api would otherwise spam ECONNREFUSED when pointer-server is down.
 */
const webApiBaseEnv = process.env.VITE_WEB_API_BASE
const webApiProxyTarget =
  process.env.VITE_DEV_API_PROXY ||
  (webApiBaseEnv === '' || (webApiBaseEnv === undefined && !isTauriCli)
    ? 'http://127.0.0.1:8787'
    : undefined)

/**
 * Mermaid ships ~40 diagram types; this build renders six of them (see
 * `src/lib/markdownMermaid.ts`). Stub the rest so Rollup does not emit their
 * chunks — the render-time gate lives in the app code, this only trims size.
 */
const UNSUPPORTED_MERMAID_CHUNKS = [
  'abnf',
  'architecture',
  'block',
  'c4',
  'cose-bilkent',
  'cynefin',
  'ebnf',
  'eventmodeling',
  'gitGraph',
  'info',
  'ishikawa',
  'journey',
  'kanban',
  'mindmap',
  'packet',
  'peg',
  'pie',
  'quadrant',
  'radar',
  'railroad',
  'requirement',
  'sankey',
  'swimlanes',
  'timeline',
  'treeView',
  'treemap',
  'venn',
  'wardley',
  'xychart'
]

const DISABLED_MERMAID_MODULE = '\0pointer:disabled-mermaid-diagram'
const disabledMermaidChunkRe = new RegExp(
  `chunks/mermaid\\.core/(?:${UNSUPPORTED_MERMAID_CHUNKS.join('|')})[^/]*$`
)
const disabledMermaidOutputRe = new RegExp(
  `^(?:${UNSUPPORTED_MERMAID_CHUNKS.join('|')})[^/]*\\.js$`
)

function dropUnsupportedMermaidDiagrams() {
  return {
    name: 'pointer:drop-unsupported-mermaid-diagrams',
    enforce: 'pre' as const,
    resolveId(source: string) {
      return disabledMermaidChunkRe.test(source) ? DISABLED_MERMAID_MODULE : null
    },
    load(id: string) {
      return id === DISABLED_MERMAID_MODULE ? 'export {}' : null
    },
    /**
     * Belt and braces: some diagrams (and the cose-bilkent layout) are reached
     * through shared mermaid chunks, so also drop the emitted files.
     */
    generateBundle(_options: unknown, bundle: Record<string, unknown>) {
      for (const fileName of Object.keys(bundle)) {
        const base = fileName.slice(fileName.lastIndexOf('/') + 1)
        if (disabledMermaidOutputRe.test(base)) delete bundle[fileName]
      }
    }
  }
}

/**
 * 纯 Web 构建的控制面地址：和桌面端共用同一个 `POINTER_API_BASE`。
 *
 * 只用 `define` 内联这一个值。**不要**改成 `envPrefix: ['POINTER_']`——
 * 那会把 `pointer.local.env` 里所有 `POINTER_*`（可能含密钥）打进公开产物。
 */
const webControlPlaneBase = (process.env.POINTER_API_BASE ?? '')
  .trim()
  .replace(/\/+$/, '')

// 部分国产/内嵌浏览器（以及 Chrome 63 的早期开发者版）能解析 ESM，但不支持
// 动态 `import()` —— 整个入口 chunk 会在解析阶段就抛
// `Uncaught SyntaxError: Unexpected token 'import'`，页面白屏。
// 打开这个开关会把所有懒加载分块内联成一个文件，产物里不再有 `import(`。
// 代价：首屏一次性下载全部 JS（约 4 MB），换来的是「任何支持 ESM 的浏览器都能跑」。
// 用法：POINTER_INLINE_CHUNKS=1 npm run build
const inlineChunks = process.env.POINTER_INLINE_CHUNKS === '1'

/** Every `*.css` under `dir`, as `{ name, css }` — one level of nesting is enough for `assets/`. */
async function readStylesheets(dir: string): Promise<Array<{ name: string; css: string }>> {
  const out: Array<{ name: string; css: string }> = []
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) out.push(...(await readStylesheets(full)))
    else if (entry.name.endsWith('.css')) {
      out.push({ name: path.relative(dir, full), css: await readFile(full, 'utf8') })
    }
  }
  return out
}

/**
 * 构建期闸门：兼容层把 `hsl(var(--x))` 改写成 `hsla(var(--x-c), 1)`，只有当某个样式表
 * 里真的存在 `--x-c` 时这条声明才有效。
 *
 * 漏掉伴随变量不会报错——`var()` 在解析阶段是合法的，替换之后才失效，浏览器只会把
 * 这条声明丢掉：颜色静默消失，没有构建错误、没有控制台警告。用法和定义通常还分在不同的
 * CSS 分块里，单文件插件无法自证，所以改成构建结束后检查整包产物。
 */
function verifyLegacyColorTwins() {
  let outDir = 'dist'
  return {
    name: 'pointer:verify-legacy-color-twins',
    apply: 'build' as const,
    configResolved(config: { build: { outDir: string } }) {
      outDir = config.build.outDir
    },
    async closeBundle() {
      const stylesheets = await readStylesheets(path.resolve(__dirname, outDir))
      if (!stylesheets.length) {
        throw new Error(
          `Chrome 63 CSS gate: no stylesheet found under ${outDir} — refusing to report success.`
        )
      }
      const missing = findMissingColorTwins(stylesheets)
      if (!missing.length) return
      const detail = missing
        .map((hit) => `  ${hit.token} used in ${hit.name}, defined nowhere`)
        .join('\n')
      throw new Error(
        `Chrome 63 CSS gate: ${missing.length} colour twin(s) referenced but never defined.\n` +
          `${detail}\n` +
          'The legacy layer rewrites hsl(var(--x)) to hsla(var(--x-c), 1); without a `-c` twin ' +
          'the declaration is invalid at computed-value time and Chrome 63 drops it silently. ' +
          'Define the token as a space-separated HSL triplet so the postcss layer can emit the ' +
          'twin, or give the reference a comma-triplet fallback.'
      )
    }
  }
}

export default defineConfig({
  plugins: [
    dropUnsupportedMermaidDiagrams(),
    vue(),
    // 医院环境还在用 Chrome 63：语法由 esbuild 降到 chrome63（见 build.target），
    // 这里只负责补 Chrome 63 缺失的运行时 API（core-js + web 平台补丁）。
    // Chrome 63 已支持 ESM，不需要 SystemJS 老包，所以关掉 legacy chunk。
    // Chrome 63 不支持 `\p{L}` 这类正则语法，esbuild 不降级，必须单独展开。
    transformUnicodePropertyRegex(),
    legacy({
      targets: ['chrome >= 63'],
      // 现代包也按 chrome63 降级：Chrome 63 支持 ESM，会走现代包，
      // 所以真正决定「能不能解析」的是 modernTargets，不是 targets。
      modernTargets: ['chrome >= 63'],
      renderLegacyChunks: false,
      modernPolyfills: true
    }),
    verifyLegacyColorTwins()
  ],
  define: {
    __POINTER_API_BASE__: JSON.stringify(webControlPlaneBase),
  },
  resolve: {
    alias: {
      '@': path.resolve(__dirname, 'src'),
      // ELK 布局不打包（mermaid 12 硬依赖 elkjs，1.4 MB）。渲染前已改写成 dagre，
      // 这里换成本地桩，elk 的代码不会进产物。见 `src/lib/elkStub.ts`。
      'elkjs/lib/elk.bundled.js': path.resolve(__dirname, 'src/lib/elkStub.ts')
    }
  },
  test: {
    environment: 'node',
    // Pins host capabilities (logical core count) so the same test cannot pass on
    // one machine and fail on another. See `src/test/setup.ts`.
    setupFiles: ['src/test/setup.ts'],
    // `scripts/**` covers the build-script guardrails (plain .mjs, no DOM).
    // `admin/web` is its own Vite project with its own `@ext` alias and local
    // vitest — run it with `npm run test:admin` (CI does both), not from here.
    include: ['src/**/*.test.ts', 'scripts/**/*.test.mjs'],
    exclude: ['**/node_modules/**', 'admin/**', 'dist/**', 'target/**']
  },
  clearScreen: false,
  build: {
    // Local Tauri + same-origin server UI; gzip matters more than raw threshold.
    chunkSizeWarningLimit: 700,
    // CSS 也要按 chrome63 压缩。默认值是 Vite 的 baseline 目标，esbuild 会把
    // `top/right/bottom/left` 合并回 `inset` 简写（Chrome 87+）——正好抵消掉
    // postcss 插件刚展开的降级，Chrome 63 上整条定位声明就没了。
    cssTarget: 'chrome63',
    rollupOptions: {
      output: inlineChunks
        ? // 内联模式下 Rollup 不接受 manualChunks，两者互斥。
          { inlineDynamicImports: true }
        : {
            manualChunks(id) {
              // 语言包（src/locales/*.json）与 vue-i18n 运行时长期不变、首屏即用：
              // 单独成 chunk 让 index 不再越过 700 kB 警告线，也不影响缓存命中。
              // 必须在 node_modules 早退之前命中。
              if (/[/\\]src[/\\]locales[/\\]/.test(id)) return 'locale-data'
          if (!id.includes('node_modules')) return
          if (/[/\\]node_modules[/\\](?:vue-i18n|@intlify)[/\\]/.test(id)) {
            return 'i18n-vendor'
          }
          if (/[/\\]node_modules[/\\](?:vue|@vue|pinia)[/\\]/.test(id)) {
            return 'vue-vendor'
          }
          if (id.includes(`${path.sep}@tauri-apps${path.sep}`) || id.includes('/@tauri-apps/')) {
            return 'tauri-vendor'
          }
          if (id.includes(`${path.sep}lucide-vue-next${path.sep}`) || id.includes('/lucide-vue-next/')) {
            return 'lucide-vendor'
          }
          if (id.includes(`${path.sep}marked${path.sep}`) || id.includes('/marked/')) {
            return 'marked-vendor'
          }
          if (id.includes(`${path.sep}chart.js${path.sep}`) || id.includes('/chart.js/')) {
            return 'chart-vendor'
          }
          if (id.includes(`${path.sep}@tanstack${path.sep}`) || id.includes('/@tanstack/')) {
            return 'virtual-vendor'
          }
        }
      }
    }
  },
  server: {
    host: host || '0.0.0.0',
    port: 1420,
    strictPort: true,
    allowedHosts: true,
    hmr: host
      ? { protocol: 'ws', host, port: 1421 }
      : undefined,
    watch: { ignored: ['**/src-tauri/**', '**/target/**'] },
    // Same-origin /api proxy for web:dev; skipped under tauri CLI (see above).
    ...(webApiProxyTarget
      ? {
          proxy: {
            '/api': {
              target: webApiProxyTarget,
              changeOrigin: true
            }
          }
        }
      : {}),
    /** Pre-transform entry + shell so first browser request returns faster in dev. */
    warmup: {
      clientFiles: [
        './src/main.ts',
        './src/styles/globals.css',
        './src/App.vue',
        './src/components/layout/AppShell.vue',
        './src/components/chat/ChatView.vue',
        './src/components/chat/Composer.vue'
      ]
    }
  }
})
