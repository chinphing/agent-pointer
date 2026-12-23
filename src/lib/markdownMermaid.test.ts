// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest'
import { parseMarkdown } from './markdownConfig'
import { canvasRgb } from './markdownChart'
import {
  isMermaidFenceLang,
  isStreamingMermaidStub,
  isSupportedMermaidSource,
  mermaidHostHtml,
  splitMermaidDiagrams,
  mermaidInitializeConfig,
  mermaidThemeCacheKey,
  mermaidThemeScheme,
  mermaidThemeVariables,
  STREAMING_MERMAID_FENCE,
  STREAMING_MERMAID_HOST_HTML,
  STREAMING_MERMAID_STUB,
  stripMermaidHostThemeOverrides,
  quoteFlowchartNodeLabels,
  quoteFlowchartSubgraphTitles,
  downgradeElkLayout,
  prepareMermaidSource,
  roundMermaidSvgRects,
  MERMAID_NODE_RX,
  MERMAID_CLUSTER_RX,
} from './markdownMermaid'
import { decodeSvgConfigAttr } from './markdownSvg'

const SAMPLE = `flowchart TD
  A[开始] --> B{是否继续?}
  B -- 是 --> C[继续]
  B -- 否 --> D[结束]`

describe('ELK 布局降级为 dagre', () => {
  it('frontmatter 里的 layout: elk 改写成 dagre', () => {
    const src = ['---', 'layout: elk', '---', 'flowchart TD', '  A --> B'].join('\n')
    expect(downgradeElkLayout(src)).toContain('layout: dagre')
    expect(downgradeElkLayout(src)).not.toContain('layout: elk')
  })

  it('嵌套在 config 下、带算法后缀的写法也能改写', () => {
    const nested = ['---', 'config:', '  layout: elk.stress', '---', 'graph TD', '  A --> B'].join('\n')
    expect(downgradeElkLayout(nested)).toContain('layout: dagre')

    const tree = ['---', 'layout: elk.mrtree', '---', 'graph TD', '  A --> B'].join('\n')
    expect(downgradeElkLayout(tree)).toContain('layout: dagre')
  })

  it('init 指令里的 layout 也改', () => {
    const src = '%%{init: {"layout": "elk"}}%%\nflowchart TD\n  A --> B'
    expect(downgradeElkLayout(src)).toContain('"layout": "dagre"')
  })

  it('正文里的同名字样不动（只有 frontmatter / init 指令会被改写）', () => {
    const src = ['---', 'title: demo', '---', 'flowchart TD', '  A["layout: elk"] --> B'].join('\n')
    expect(downgradeElkLayout(src)).toContain('A["layout: elk"]')
  })

  it('没有 frontmatter 时原样返回', () => {
    const src = 'flowchart TD\n  A --> B'
    expect(downgradeElkLayout(src)).toBe(src)
  })
})

describe('isMermaidFenceLang', () => {
  it('accepts mermaid only (case-insensitive)', () => {
    expect(isMermaidFenceLang('mermaid')).toBe(true)
    expect(isMermaidFenceLang('Mermaid')).toBe(true)
    expect(isMermaidFenceLang('svg')).toBe(false)
    expect(isMermaidFenceLang('chartjs')).toBe(false)
    expect(isMermaidFenceLang('')).toBe(false)
  })
})

describe('mermaidHostHtml', () => {
  it('encodes raw mermaid source in data-mermaid-config', () => {
    const html = mermaidHostHtml(SAMPLE)
    expect(html).toContain('class="md-mermaid')
    expect(html).toContain('data-mermaid-config=')
    const encoded = html.match(/data-mermaid-config="([^"]+)"/)?.[1]
    expect(encoded).toBeTruthy()
    expect(decodeSvgConfigAttr(encoded!)).toBe(SAMPLE)
  })

  it('includes toolbar/frame/source slots', () => {
    const html = mermaidHostHtml(SAMPLE)
    expect(html).toContain('md-mermaid-toolbar')
    expect(html).toContain('md-mermaid-frame')
    expect(html).toContain('md-mermaid-source')
  })

  it('emits one host per diagram when a fence has multiple diagrams', () => {
    const multi = [
      'flowchart LR',
      '  A --> B',
      'flowchart TD',
      '  C --> D',
      'sequenceDiagram',
      '  Alice->>Bob: hi',
    ].join('\n')
    const html = mermaidHostHtml(multi)
    const configs = [...html.matchAll(/data-mermaid-config="([^"]+)"/g)].map(m =>
      decodeSvgConfigAttr(m[1]!)
    )
    expect(configs).toEqual([
      'flowchart LR\n  A --> B',
      'flowchart TD\n  C --> D',
      'sequenceDiagram\n  Alice->>Bob: hi',
    ])
    expect((html.match(/<div class="md-mermaid group"/g) || []).length).toBe(3)
  })
})

describe('splitMermaidDiagrams', () => {
  it('keeps a single diagram intact', () => {
    expect(splitMermaidDiagrams(SAMPLE)).toEqual([SAMPLE])
  })

  it('splits at diagram headers, not inside node labels', () => {
    const source = [
      'flowchart TD',
      '  A["flowchart LR"] --> B',
      '  B --> C',
    ].join('\n')
    expect(splitMermaidDiagrams(source)).toEqual([source])
  })

  it('drops dash separator lines between diagrams', () => {
    const multi = [
      'flowchart LR',
      '  A --> B',
      '——————',
      'flowchart TD',
      '  C --> D',
      '——————',
    ].join('\n')
    expect(splitMermaidDiagrams(multi)).toEqual([
      'flowchart LR\n  A --> B',
      'flowchart TD\n  C --> D',
    ])
  })
})

describe('isStreamingMermaidStub', () => {
  it('detects the pending stub marker', () => {
    expect(isStreamingMermaidStub(STREAMING_MERMAID_STUB)).toBe(true)
    expect(isStreamingMermaidStub(SAMPLE)).toBe(false)
  })
})

describe('parseMarkdown mermaid fences', () => {
  it('emits an md-mermaid host for a closed fence', () => {
    const html = parseMarkdown('流程如下：\n\n```mermaid\n' + SAMPLE + '\n```')
    expect(html).toContain('class="md-mermaid')
    expect(html).toContain('data-mermaid-config=')
    const encoded = html.match(/data-mermaid-config="([^"]+)"/)?.[1]
    expect(encoded).toBeTruthy()
    expect(decodeSvgConfigAttr(encoded!)).toBe(SAMPLE)
  })

  it('renders multiple diagrams in one fence as separate hosts', () => {
    const multi = 'flowchart LR\n  A --> B\nflowchart TD\n  C --> D'
    const html = parseMarkdown('```mermaid\n' + multi + '\n```')
    expect((html.match(/<div class="md-mermaid group"/g) || []).length).toBe(2)
    const configs = [...html.matchAll(/data-mermaid-config="([^"]+)"/g)].map(m =>
      decodeSvgConfigAttr(m[1]!)
    )
    expect(configs).toEqual(['flowchart LR\n  A --> B', 'flowchart TD\n  C --> D'])
  })

  it('emits the pending host for the streaming stub', () => {
    const html = parseMarkdown(STREAMING_MERMAID_FENCE)
    expect(html).toContain('md-mermaid--pending')
    expect(html).toContain('md-mermaid-status-pending')
  })

  it('keeps non-mermaid code fences as code blocks', () => {
    const html = parseMarkdown('```js\nconst a = 1\n```')
    expect(html).not.toContain('md-mermaid')
    expect(html).toContain('code-block')
    expect(html).toContain('fence-block-lang')
    expect(html).toContain('>js</div>')
    expect(html).toContain('<span class="token-keyword">const</span>')
    expect(html).toContain('<span class="token-number">1</span>')
  })

  it('stubs only incomplete fences while streaming', () => {
    const open = parseMarkdown('前文\n\n```mermaid\nflowchart TD\n  A[开始]\n', {
      streamingMermaid: true,
    })
    expect(open).toContain('md-mermaid--pending')

    const closed = parseMarkdown(
      '前文\n\n```mermaid\n' + SAMPLE + '\n```\n\n后文…',
      { streamingMermaid: true }
    )
    expect(closed).toContain('class="md-mermaid')
    expect(closed).not.toContain('md-mermaid--pending')
  })
})

describe('mermaid host theme', () => {
  function paintScheme(mode: 'light' | 'dark') {
    const root = document.documentElement
    root.classList.remove('light', 'dark')
    root.classList.add(mode)
    if (mode === 'dark') {
      root.style.setProperty('--foreground', '240 6% 96%')
      root.style.setProperty('--card', '240 4% 11%')
      root.style.setProperty('--fence-bg', '240 4% 8%')
      root.style.setProperty('--accent', '211 100% 58%')
      root.style.setProperty('--danger', '4 72% 58%')
      root.style.setProperty('--mermaid-cluster', '240 5% 16%')
      root.style.setProperty('--mermaid-node', '240 5% 22%')
      root.style.setProperty('--mermaid-node-border', '240 8% 42%')
      root.style.setProperty('--mermaid-edge', '240 6% 72%')
    } else {
      root.style.setProperty('--foreground', '240 6% 10%')
      root.style.setProperty('--card', '0 0% 100%')
      root.style.setProperty('--fence-bg', '0 0% 100%')
      root.style.setProperty('--accent', '211 100% 46%')
      root.style.setProperty('--danger', '4 78% 50%')
      root.style.setProperty('--mermaid-cluster', '240 5% 96%')
      root.style.setProperty('--mermaid-node', '0 0% 100%')
      root.style.setProperty('--mermaid-node-border', '240 8% 82%')
      root.style.setProperty('--mermaid-edge', '240 6% 68%')
    }
  }

  it('maps CSS tokens and follows html.dark', () => {
    paintScheme('dark')
    expect(mermaidThemeScheme()).toBe('dark')
    const vars = mermaidThemeVariables()
    expect(vars.darkMode).toBe(true)
    expect(vars.clusterBkg).toBe(canvasRgb('--mermaid-cluster', '240 5% 16%'))
    expect(vars.nodeBkg).toBe(canvasRgb('--mermaid-node', '240 5% 22%'))
    expect(vars.primaryTextColor).toBe(canvasRgb('--foreground', '240 6% 96%'))
    expect(vars.lineColor).toBe(canvasRgb('--mermaid-edge', '240 6% 72%'))
    expect(vars.nodeBorder).toBe(canvasRgb('--mermaid-node-border', '240 8% 42%'))
    expect(vars.strokeWidth).toBe(1.5)
    expect(vars.nodeBkg).not.toBe(canvasRgb('--card', '240 4% 11%'))
    expect(vars.background).toBe(canvasRgb('--fence-bg', '240 4% 8%'))
    expect(String(vars.clusterBkg)).not.toMatch(/#fff4dd|#ffffde/i)
    expect(mermaidThemeCacheKey('abc')).toBe('dark|abc')

    paintScheme('light')
    expect(mermaidThemeScheme()).toBe('light')
    const light = mermaidThemeVariables()
    expect(light.darkMode).toBe(false)
    expect(light.clusterBkg).toBe(canvasRgb('--mermaid-cluster', '240 5% 96%'))
    expect(light.nodeBkg).toBe(canvasRgb('--mermaid-node', '0 0% 100%'))
    expect(light.background).toBe(canvasRgb('--fence-bg', '0 0% 100%'))
    expect(light.nodeBorder).toBe(canvasRgb('--mermaid-node-border', '240 8% 82%'))
    expect(light.lineColor).toBe(canvasRgb('--mermaid-edge', '240 6% 68%'))
    expect(mermaidInitializeConfig().theme).toBe('base')
    expect(mermaidInitializeConfig().htmlLabels).toBe(false)
    expect(mermaidInitializeConfig().flowchart.htmlLabels).toBe(false)
    expect(mermaidInitializeConfig().flowchart.padding).toBe(12)
    // elkjs is aliased to a rejecting stub (1.4 MB, never wanted). Mermaid 12
    // reaches for ELK when no layout is pinned, so every flowchart failed with
    // 图示语法错误 until dagre was pinned here.
    expect(mermaidInitializeConfig().flowchart.layout).toBe('dagre')
  })

  it('accepts the supported diagram type ids and rejects the rest', () => {
    const supported = [
      'flowchart',
      'flowchart-v2',
      'sequence',
      'class',
      'classDiagram',
      'state',
      'stateDiagram',
      'er',
      'gantt',
    ]
    for (const type of supported) {
      expect(isSupportedMermaidSource({ detectType: () => type }, 'x')).toBe(true)
    }
    const rejected = [
      'pie',
      'gitGraph',
      'mindmap',
      'xychart',
      'timeline',
      'sankey',
      'c4',
      'block',
      'info',
      'journey',
      'quadrantChart',
      'requirement',
      'architecture',
      'kanban',
    ]
    for (const type of rejected) {
      expect(isSupportedMermaidSource({ detectType: () => type }, 'x')).toBe(false)
    }
  })

  it('lets Mermaid report its own error when no diagram type is detected', () => {
    const detectType = () => {
      throw new Error('No diagram type detected')
    }
    expect(isSupportedMermaidSource({ detectType }, 'nonsense')).toBe(true)
  })

  it('strips init directives and keeps the diagram body', () => {
    const raw = `%%{init: {'theme':'dark', 'themeVariables': {'primaryColor':'#fff4dd'}}}%%\nflowchart TD\n  A[开始] --> B[结束]`
    const stripped = stripMermaidHostThemeOverrides(raw)
    expect(stripped).toContain('flowchart TD')
    expect(stripped).toContain('A[开始]')
    expect(stripped).not.toMatch(/%%\{/)
    expect(stripped).not.toContain('#fff4dd')
  })

  it('quotes flowchart [] labels that would parse as stadium or HTML', () => {
    expect(quoteFlowchartNodeLabels('flowchart TD\n  A[开始] --> B[结束]')).toContain('A[开始]')
    expect(
      quoteFlowchartNodeLabels('flowchart LR\n  F[draft.json (draft_version 2)] --> G[ok]')
    ).toContain('F["draft.json (draft_version 2)"]')
    const src = `flowchart LR
    A[材料文件<br/>PDF/JPG/DOCX/zip] --> B[材料登记]
    E[v2 语义草稿<br/>draft.json (draft_version 2)] --> F[ok]`
    const quoted = quoteFlowchartNodeLabels(src)
    expect(quoted).toContain('A["材料文件<br>PDF/JPG/DOCX/zip"]')
    expect(quoted).toContain('E["v2 语义草稿<br>draft.json (draft_version 2)"]')
    expect(prepareMermaidSource(src)).toBe(quoted)
  })

  it('quotes [] labels that contain nested empty brackets', () => {
    const src = `flowchart TD
  MJ[match.json<br/>vouchers[]/matches[]]
  AJ[assignment.json<br/>assignments[].vouchers[]]`
    const quoted = quoteFlowchartNodeLabels(src)
    expect(quoted).toContain('MJ["match.json<br>vouchers[]/matches[]"]')
    expect(quoted).toContain('AJ["assignment.json<br>assignments[].vouchers[]"]')
    expect(quoted).not.toContain('vouchers["]')
  })

  it('quotes subgraph titles with fullwidth punctuation or ASCII parens', () => {
    expect(quoteFlowchartSubgraphTitles('flowchart LR\n  subgraph 明细路径\n    A[x]\n  end')).toContain(
      'subgraph 明细路径'
    )
    expect(
      quoteFlowchartSubgraphTitles('flowchart LR\n  subgraph 明细路径（入账，正确）\n    A[x]\n  end')
    ).toContain('subgraph "明细路径（入账，正确）"')
    expect(
      quoteFlowchartSubgraphTitles('flowchart LR\n  subgraph 表一路径(展示)\n    A[x]\n  end')
    ).toContain('subgraph "表一路径(展示)"')
    expect(
      quoteFlowchartSubgraphTitles('flowchart LR\n  subgraph "已加引号（入账）"\n    A[x]\n  end')
    ).toContain('subgraph "已加引号（入账）"')
    expect(
      quoteFlowchartSubgraphTitles('flowchart LR\n  subgraph s1[foo(bar)]\n    A[x]\n  end')
    ).toContain('subgraph s1["foo(bar)"]')
  })

  it('leaves non-flowchart diagrams unchanged', () => {
    const seq = 'sequenceDiagram\n  A[not a node]->>B: hi'
    expect(quoteFlowchartNodeLabels(seq)).toBe(seq)
  })

  it('parses a model flowchart whose unquoted labels include parentheses', async () => {
    const raw = `flowchart LR
    A[材料文件<br/>PDF/JPG/DOCX/zip] --> B[材料登记<br/>material_registry.register]
    B --> C[事实提取<br/>register_extract/classify<br/>facts/*.json]
    C --> D[阶段门禁<br/>check_material_readiness<br/>check_invoice_verify<br/>check_attachment_upload]
    D --> E[组装<br/>_assemble_draft / fast 链]
    E --> F[v2 语义草稿<br/>draft.json (draft_version 2)]
    F --> G[提交前校验<br/>validate_v2_before_submit]
    G --> H[平台 flat 载荷<br/>v2_draft_to_flat → semantic_to_payload]
    H --> I[后处理+sanitize<br/>_apply_flat_postprocess + detail_integrity]
    I --> J[requestOperation save<br/>workflow.save]
    J --> K[送审<br/>workflow.submit_form / _submit_opinion]`
    const mermaid = (await import('mermaid')).default
    mermaid.initialize(mermaidInitializeConfig())
    await mermaid.parse(prepareMermaidSource(raw))
  })

  it('parses a flowchart whose unquoted subgraph titles use fullwidth punctuation', async () => {
    const raw = `flowchart LR
  subgraph 明细路径（入账，正确）
    MF[会议费发票] --> A1[按参会人/均摊解析] --> D1[detail_1 其他金额 每人1200 ✅]
    HI[无入住人住宿发票] --> A2[账单匹配归属] --> D2[detail_1 住宿费 每人664 ✅]
  end
  subgraph 表一路径（展示，掉队）
    TT[traveler_tickets<br>只装交通+有入住人住宿] --> T1[表一 显示归属人 ✅]
    MF2[会议费发票] --> FB[兜底补行<br>硬编码 未归属 ⚠️]
    HI2[无入住人住宿发票] --> FB
  end
  D1 -. 没被表一读取 .-> X[❌ 不一致]
  D2 -. 没被表一读取 .-> X`
    expect(prepareMermaidSource(raw)).toContain('subgraph "明细路径（入账，正确）"')
    expect(prepareMermaidSource(raw)).toContain('subgraph "表一路径（展示，掉队）"')
    const mermaid = (await import('mermaid')).default
    mermaid.initialize(mermaidInitializeConfig())
    await mermaid.parse(prepareMermaidSource(raw))
  })

  it('parses a flowchart whose node labels include vouchers[]', async () => {
    const raw = `flowchart TD
  V[支付凭证] --> R1{卡号匹配}
  R1 -- 全等/尾4 命中 --> M[matched_traveler 硬归属]
  R1 -- 未命中 --> R2{说明链软确认}
  R2 -- 声明人+关联发票唯一 --> P[PROPOSED_FROM_EXPLANATION<br/>软确认, 不硬落]
  R2 -- 未决 --> U[待确认 matched_traveler=null]
  M --> MJ[match.json<br/>vouchers[]/matches[]]
  P --> MJ
  U --> MJ
  M -. 写回同步 _persist_assigned_travelers_to_match .-> AJ[assignment.json<br/>assignments[].vouchers[]]
  MJ --> C1[verify R2 / 面板 C5 / 未归属判定]
  AJ --> C2[detail_4 付款行]`
    const prepared = prepareMermaidSource(raw)
    expect(prepared).toContain('MJ["match.json<br>vouchers[]/matches[]"]')
    expect(prepared).toContain('AJ["assignment.json<br>assignments[].vouchers[]"]')
    const mermaid = (await import('mermaid')).default
    mermaid.initialize(mermaidInitializeConfig())
    await mermaid.parse(prepared)
  })

  it('rounds flowchart node and cluster rects', () => {
    const raw = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 80">
  <g class="node"><rect width="80" height="32" class="basic label-container"/></g>
  <g class="cluster"><rect width="180" height="70"/></g>
  <g class="node"><rect class="text" width="40" height="12"/></g>
  <g class="edgeLabel"><rect width="20" height="10"/></g>
</svg>`
    const rounded = roundMermaidSvgRects(raw)
    expect(rounded).toContain(`rx="${MERMAID_NODE_RX}"`)
    expect(rounded).toContain(`ry="${MERMAID_NODE_RX}"`)
    expect(rounded).toContain(`rx="${MERMAID_CLUSTER_RX}"`)
    expect(rounded).not.toMatch(/class="text"[^>]*rx=/)
    expect(rounded).not.toMatch(/edgeLabel[\s\S]*rx="/)
  })

  it('rounds flowchart decision diamonds into quadratic paths', () => {
    const raw = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120">
  <g class="node"><polygon class="label-container" points="60,10 110,60 60,110 10,60"/></g>
</svg>`
    const rounded = roundMermaidSvgRects(raw)
    expect(rounded.toLowerCase()).not.toContain('<polygon')
    expect(rounded).toMatch(/<path[^>]*d="M/)
    expect(rounded).toContain('Q')
    expect(rounded).toContain('label-container')
  })
})
