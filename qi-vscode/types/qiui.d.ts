/**
 * QiUI —— qi-web 官方双模前端微框架 TypeScript 类型声明。
 *
 * 在任意纯 JS / TS 项目中通过 jsconfig.json / tsconfig.json 引入本文件，
 * 或安装 `qi-language` VS Code 扩展，即可获得 `window.Qi` / `Qi.*` 的完整
 * 自动补全、悬停中文文档与 Cmd+Click 跳转定义支持。
 */

declare namespace QiUI {
  // ── 响应式内核（Signals & Store）────────────────────────────────

  export type CleanupFn = () => void;
  export type Disposer = () => void;

  /** 可读写响应式信号：无参调用读取并建立依赖追踪，传参调用写入并触发订阅更新。 */
  export interface Signal<T> {
    (): T;
    (next: T): T;
    value: T;
    /** 读取当前值但不建立依赖追踪。 */
    peek(): T;
    /** 基于旧值计算新值并写入。 */
    update(fn: (prev: T) => T): T;
    readonly __qiSignal: true;
  }

  /** 只读响应式信号（如 computed 衍生值）。 */
  export interface ReadonlySignal<T> {
    (): T;
    readonly value: T;
    /** 读取当前值但不建立依赖追踪。 */
    peek(): T;
    readonly __qiSignal: true;
  }

  // ── 模板组件轨（Tagged Template & Web Components）─────────────────

  export interface TemplateResult {
    readonly strings: TemplateStringsArray;
    readonly values: unknown[];
    readonly isSvg: boolean;
  }

  export interface UnsafeHtml {
    readonly html: string;
  }

  export interface KeyedEach<T = unknown> {
    readonly items: T[] | (() => T[]);
    readonly keyFn: (item: T, index: number) => string | number;
    readonly renderItem: (item: T, index: number) => unknown;
  }

  export interface ScopeHelpers {
    /** 当前绑定 `q-scope` 的宿主 DOM 元素。 */
    el: Element;
    /** 作用域挂载完成后执行，可返回清理函数。 */
    onMount(fn: (state: Record<string, unknown>) => void | CleanupFn): void;
    /** 作用域卸载时执行的清理回调。 */
    onCleanup(fn: CleanupFn): void;
  }

  export type ScopeFactory = (ctx: ScopeHelpers) => Record<string, unknown>;

  export interface ComponentContext {
    /** 组件宿主元素。 */
    el: Element | null;
    /** 默认与具名 `<slot>` 投影内容集合。 */
    slots: {
      default: Node[];
      named: Record<string, Node[]>;
      has(name?: string): boolean;
    };
    /** 组件挂载完成后执行，可返回清理函数。 */
    onMount(fn: () => void | CleanupFn): void;
    /** 组件卸载时执行的清理回调。 */
    onCleanup(fn: CleanupFn): void;
    /** 向外派发冒泡 CustomEvent（HTML 侧可用 `@eventName` 监听）。 */
    emit(name: string, detail?: unknown): void;
  }

  export type ComponentSetup<P = Record<string, unknown>> = (
    props: P,
    ctx: ComponentContext,
  ) => TemplateResult | Node | string | null | undefined;

  export interface QiCustomElement extends HTMLElement {
    __qiSetProp?(name: string, value: unknown): void;
    __qiProps?: Record<string, unknown>;
  }

  // ── 协议层（REST API / Live JSON / AI Stream / Workflow）──────────

  export interface ApiError extends Error {
    readonly status: number;
    readonly code: string;
    readonly data: unknown;
  }

  export interface ApiErrorConstructor {
    new (status: number, message: string, code?: string, data?: unknown): ApiError;
    readonly prototype: ApiError;
  }

  export interface ApiClientOptions {
    baseUrl?: string;
    headers?: Record<string, string>;
    onUnauthorized?: (err: ApiError) => void;
    onError?: (err: ApiError) => void;
  }

  export interface RequestOptions {
    headers?: Record<string, string>;
    signal?: AbortSignal;
    silent?: boolean;
  }

  export interface ResourceHandle<T> {
    readonly data: ReadonlySignal<T | null>;
    readonly loading: ReadonlySignal<boolean>;
    readonly error: ReadonlySignal<ApiError | null>;
    reload(): Promise<T | null>;
    mutate(next: T | null): void;
  }

  export interface ActionHandle<A extends unknown[], R> {
    readonly loading: ReadonlySignal<boolean>;
    readonly error: ReadonlySignal<ApiError | null>;
    readonly data: ReadonlySignal<R | null>;
    run(...args: A): Promise<R>;
  }

  /** 带签名 Cookie、401 鉴权拦截与统一错误处理的 REST/JSON 客户端。 */
  export interface ApiClient {
    request<T = unknown>(method: string, url: string, body?: unknown, opts?: RequestOptions): Promise<T>;
    get<T = unknown>(url: string, opts?: RequestOptions): Promise<T>;
    post<T = unknown>(url: string, body?: unknown, opts?: RequestOptions): Promise<T>;
    put<T = unknown>(url: string, body?: unknown, opts?: RequestOptions): Promise<T>;
    patch<T = unknown>(url: string, body?: unknown, opts?: RequestOptions): Promise<T>;
    del<T = unknown>(url: string, opts?: RequestOptions): Promise<T>;
    resource<T = unknown>(urlOrFn: string | (() => string | null), initial?: T | null): ResourceHandle<T>;
    action<A extends unknown[], R>(fn: (...args: A) => Promise<R>): ActionHandle<A, R>;
    onUnauthorized(handler: (err: ApiError) => void): void;
    onError(handler: (err: ApiError) => void): void;
  }

  export interface LiveHandle<T = Record<string, unknown>> {
    readonly state: ReadonlySignal<T>;
    readonly connected: ReadonlySignal<boolean>;
    readonly error: ReadonlySignal<boolean>;
    send(event: string, payload?: unknown): void;
    close(): void;
  }

  export interface LiveOptions<T = Record<string, unknown>> {
    initial?: T;
    onState?: (state: T) => void;
    onEvent?: (ev: unknown) => void;
  }

  // ── AI 代理流式协议层（qi-harness / qi-web）──────────────────────

  export type ToolStatus = 'running' | 'done' | 'error';

  export type ToolDescriptor =
    | string
    | {
        label: string;
        target?: (args: Record<string, unknown>) => string;
      };

  export type ToolLabelMap = Record<string, ToolDescriptor>;

  export interface AgentToolCall {
    id: string;
    name: string;
    label: string;
    target: string;
    args: Record<string, unknown> | null;
    argsText: string;
    status: ToolStatus;
    summary?: string;
    /** 工具完整返回；服务端打开 配置流事件带工具输出 才有。 */
    output?: unknown;
  }

  /** 一次运行的令牌用量（各轮相加）。 */
  export interface AgentUsage {
    prompt: number;
    completion: number;
    total: number;
  }

  export type AgentStep =
    | { kind: 'thought'; text: string }
    | { kind: 'tools'; items: AgentToolCall[] };

  export interface ParsedAgentMessage {
    steps: AgentStep[];
    tools: AgentToolCall[];
    answer: string;
    hasProcess: boolean;
    toolCount: number;
    runningCount: number;
  }

  export interface AgentStreamSnapshot extends ParsedAgentMessage {
    model: string;
    rawText: string;
    streaming: boolean;
    activeTool: AgentToolCall | null;
    error: string | null;
  }

  export interface AiStreamOptions {
    url: string;
    onChunk?: (chunk: string, fullText: string) => void;
    onTool?: (toolName: string) => void;
    onDone?: (fullText: string) => void;
    onError?: (ev: Event) => void;
  }

  export interface AiStreamHandle {
    readonly text: ReadonlySignal<string>;
    readonly streaming: ReadonlySignal<boolean>;
    readonly activeTool: ReadonlySignal<string>;
    readonly error: ReadonlySignal<boolean>;
    abort(): void;
  }

  export interface AgentChatStreamOptions {
    /** SSE 或 WebSocket 端点地址。 */
    url: string;
    /** 传输协议，默认自动探测（POST 走 fetch SSE，ws:// 走 WebSocket）。 */
    transport?: 'auto' | 'sse' | 'eventsource' | 'ws';
    method?: 'POST' | 'GET';
    headers?: Record<string, string>;
    body?: unknown;
    model?: string;
    /** 工具名到中文展示名/目标摘要的映射表。 */
    toolLabels?: ToolLabelMap;
    autoStart?: boolean;
    onUsage?: (usage: AgentUsage) => void;
    onMeta?: (meta: Record<string, unknown>) => void;
    onTool?: (tool: AgentToolCall) => void;
    onUpdate?: (snap: AgentStreamSnapshot) => void;
    onDone?: (snap: AgentStreamSnapshot) => void;
    onError?: (err: Error) => void;
  }

  export interface AgentChatStreamHandle {
    readonly model: ReadonlySignal<string>;
    readonly steps: ReadonlySignal<AgentStep[]>;
    readonly tools: ReadonlySignal<AgentToolCall[]>;
    readonly answer: ReadonlySignal<string>;
    readonly rawText: ReadonlySignal<string>;
    readonly streaming: ReadonlySignal<boolean>;
    readonly activeTool: ReadonlySignal<AgentToolCall | null>;
    readonly error: ReadonlySignal<string | null>;
    readonly usage: ReadonlySignal<AgentUsage | null>;
    readonly connected: ReadonlySignal<boolean>;
    send(message: string, extra?: Record<string, unknown>): void;
    abort(): void;
  }

  export interface ChatSessionMessage {
    id: string;
    role: 'user' | 'assistant';
    label: string;
    text: string;
    steps?: AgentStep[];
    answer?: string;
    streaming?: boolean;
  }

  export interface ChatSessionOptions {
    /** 流式对话 API 端点，如 `/api/chat/stream`。 */
    url: string;
    method?: 'POST' | 'GET';
    /** 工具展示名映射表。 */
    toolLabels?: ToolLabelMap;
    /** 每次收到新 token 后自动滚底的容器 CSS 选择器。 */
    scrollSelector?: string;
    /** 返回默认模型展示名称。 */
    getModel?: () => string;
    /** 返回当前响应式的消息数组（如 `this.chatMessages`）。 */
    getMessages: () => ChatSessionMessage[];
    /** 切换发送忙碌状态回调。 */
    setBusy?: (busy: boolean) => void;
    /** 流式输出完成后的回调（可用于刷新历史记录）。 */
    onDone?: (snap: AgentStreamSnapshot) => void;
  }

  /** 复用型 AI 流式对话会话控制器。 */
  export interface ChatSessionController {
    /** 发出一条用户消息并启动流式回复；忙碌或空文本时返回 false。 */
    send(userDisplayText: string, body?: unknown): boolean;
    /** 中止当前进行中的流式请求。 */
    abort(): void;
    isBusy(): boolean;
    /** 是否处于发出消息后等待首字节返回阶段。 */
    waitingFirstByte(): boolean;
  }

  export interface WorkflowOptions {
    runUrl: string;
    resumeUrl: string;
    client?: ApiClient;
  }

  export interface WorkflowStateResponse {
    ok?: boolean;
    run_id?: string;
    interrupted?: boolean;
    interrupt_question?: string;
    state?: Record<string, unknown>;
  }

  export interface WorkflowHandle {
    readonly running: ReadonlySignal<boolean>;
    readonly interrupted: ReadonlySignal<boolean>;
    readonly runId: ReadonlySignal<string>;
    readonly question: ReadonlySignal<string>;
    readonly state: ReadonlySignal<Record<string, unknown> | null>;
    readonly error: ReadonlySignal<string | null>;
    run(payload?: Record<string, unknown>): Promise<WorkflowStateResponse>;
    resume(decision: string, extra?: Record<string, unknown>): Promise<WorkflowStateResponse>;
    reset(): void;
  }

  export interface JsonPatchOperation {
    op: 'add' | 'remove' | 'replace' | 'move' | 'copy' | 'test';
    path: string;
    value?: unknown;
    from?: string;
  }

  export interface AgentStreamAccumulator {
    reset(): void;
    setModel(model: string): void;
    setStreaming(streaming: boolean): void;
    pushDelta(text: string): AgentStreamSnapshot;
    pushThought(text: string): AgentStreamSnapshot;
    pushToolStart(name: string, args?: Record<string, unknown> | string | null, id?: string): AgentStreamSnapshot;
    pushToolEnd(name: string, ok?: boolean, summary?: string, id?: string): AgentStreamSnapshot;
    snapshot(): AgentStreamSnapshot;
  }

  export interface AiNamespace {
    /** 消费简单 GET EventSource SSE 文本流。 */
    stream(opts: AiStreamOptions): AiStreamHandle;
    /** 统一 SSE（POST fetch / GET EventSource）+ WebSocket 结构化代理流。 */
    chatStream(opts: AgentChatStreamOptions): AgentChatStreamHandle;
    /** 创建可复用的 AI 流式对话会话控制器（自动管理消息列表、工具步骤、首字态与滚底）。 */
    createChatSession(opts: ChatSessionOptions): ChatSessionController;
    /** 将原始代理流文本解析为结构化思考/工具步骤 + 最终正文。 */
    parseAgentStream(rawText: string, opts?: { streaming?: boolean; toolLabels?: ToolLabelMap }): ParsedAgentMessage;
    /** 格式化单个工具调用条目。 */
    formatToolCall(
      name: string,
      argsInput: Record<string, unknown> | string | null | undefined,
      status: ToolStatus,
      toolLabels?: ToolLabelMap,
      id?: string,
      summary?: string,
    ): AgentToolCall;
    /** 代理结构化流事件累加器构造器。 */
    AgentStreamAccumulator: new (opts?: { model?: string; toolLabels?: ToolLabelMap }) => AgentStreamAccumulator;
    /** 创建 HITL 持久化图工作流中断/恢复状态机。 */
    workflow(opts: WorkflowOptions): WorkflowHandle;
    /** 渐进 Markdown 与结构化图元/卡片富渲染器。 */
    rich(el: Element, markdown: string, actionUrl?: string): void;
    /** 应用 RFC 6902 JSON Patch 数组。 */
    patch<T>(doc: T, ops: JsonPatchOperation[]): T;
  }

  // ── 路由、主题、热重载与 UI 原语 ──────────────────────────────────

  export interface RouteMatch {
    path: string;
    name: string;
    params: Record<string, string>;
    query: Record<string, string>;
    hash: string;
    meta: Record<string, unknown>;
  }

  export interface RouteRecord {
    path: string;
    name?: string;
    meta?: Record<string, unknown>;
  }

  export interface RouterOptions {
    /** 路由模式：`'history'`（HTML5 路径）或 `'hash'`（默认）。 */
    mode?: 'hash' | 'history';
    routes?: RouteRecord[];
    /** 全局前置守卫：返回 `false` 拦截，返回路径字符串重定向。 */
    beforeEach?: (to: RouteMatch, from: RouteMatch) => boolean | string | void;
  }

  export interface Router {
    readonly route: ReadonlySignal<RouteMatch>;
    push(to: string): void;
    replace(to: string): void;
    back(): void;
    isActive(path: string, exact?: boolean): boolean;
    destroy(): void;
  }

  export type ThemeMode = 'light' | 'dark' | 'system';
  export type ResolvedTheme = 'light' | 'dark';

  export interface ThemeController {
    readonly mode: ReadonlySignal<ThemeMode>;
    readonly resolved: ReadonlySignal<ResolvedTheme>;
    set(next: ThemeMode): void;
    toggle(): ResolvedTheme;
    cycle(): ThemeMode;
  }

  export type ColorScheme = 'green_up' | 'red_up';

  export interface PrefsData {
    currency?: string;
    color_scheme?: ColorScheme;
    /** 1 单位该币种折合多少基准币。 */
    rates?: Record<string, number>;
  }

  export interface PrefsController {
    readonly currency: ReadonlySignal<string>;
    readonly colorScheme: ReadonlySignal<ColorScheme>;
    readonly rates: ReadonlySignal<Record<string, number>>;
    apply(p: PrefsData): void;
    load(url?: string): Promise<void>;
    save(next: PrefsData, url?: string): Promise<void>;
    /** 换算金额；缺汇率时返回 null。 */
    convert(amount: number, from: string, to: string): number | null;
    /** 换算成用户选的币种并格式化。 */
    money(amount: number, from: string, autoCurrency?: string): string;
  }

  export interface VersionCheckHandle {
    check(apiMissing?: boolean): Promise<void>;
    stop(): void;
  }

  export interface LiveReloadHandle {
    stop(): void;
  }

  export type ToastKind = 'info' | 'ok' | 'warn' | 'err';

  export interface ModalController {
    readonly open: Signal<boolean>;
    show(): void;
    hide(): void;
    toggle(): void;
  }

  /** QiUI 顶层命名空间（挂载于 `window.Qi` 与 `window.qi`）。 */
  export interface QiFramework {
    readonly version: string;

    // ── 响应式内核 ──
    /** 创建可读写响应式信号。 */
    signal<T>(initial: T): Signal<T>;
    /** 创建自动追踪依赖的衍生只读信号。 */
    computed<T>(fn: () => T): ReadonlySignal<T>;
    /** 创建响应式副作用，返回停止函数。 */
    effect(fn: () => void | CleanupFn): Disposer;
    /** 批量合并多次信号写入，结束后一次性刷新订阅者。 */
    batch<T>(fn: () => T): T;
    /** 在不建立响应式依赖追踪的前提下执行回调。 */
    untrack<T>(fn: () => T): T;
    /** 创建独立的响应式所有权根作用域。 */
    createRoot<T>(fn: (dispose: Disposer) => T): T;
    /** 注册当前响应式作用域销毁时的清理回调。 */
    onCleanup(fn: CleanupFn): void;
    /** 创建深层 Proxy 响应式状态对象。 */
    store<T extends object>(initial: T): T;
    /** 获取响应式 store 背后的原始非代理对象。 */
    toRaw<T>(obj: T): T;
    /** 判断值是否为 QiUI Signal。 */
    isSignal(v: unknown): v is Signal<unknown> | ReadonlySignal<unknown>;

    // ── 模板与组件轨 ──
    /** 零构建 HTML 响应式标签模板。 */
    html(strings: TemplateStringsArray, ...values: unknown[]): TemplateResult;
    /** 零构建 SVG 响应式标签模板。 */
    svg(strings: TemplateStringsArray, ...values: unknown[]): TemplateResult;
    /** Keyed 响应式列表渲染，复用 DOM 节点。 */
    each<T>(
      items: T[] | (() => T[]),
      keyFn: (item: T, index: number) => string | number,
      renderItem: (item: T, index: number) => unknown,
    ): KeyedEach<T>;
    /** 标记为受信任的原始 HTML 片段（不转义）。 */
    unsafeHtml(htmlStr: string): UnsafeHtml;
    /** 判断值是否为 QiUI TemplateResult。 */
    isTemplate(v: unknown): v is TemplateResult;
    /** 将 TemplateResult 渲染挂载到目标容器，返回清理函数。 */
    render(view: TemplateResult | Node | string | null | undefined, container: Element): Disposer;
    /** 注册轻量函数组件（配合 `q-component="name"` 使用）。 */
    component<P = Record<string, unknown>>(name: string, setup: ComponentSetup<P>): void;
    /** 定义标准 Light DOM Web Component（如 `<qi-price-chart>`，支持响应式 `:prop`、`@event` 与 `<slot>`）。 */
    define<P = Record<string, unknown>>(tagName: string, setup: ComponentSetup<P>): void;
    /** 以编程方式将已注册组件挂载到指定容器。 */
    mountComponent<P = Record<string, unknown>>(
      name: string,
      container: Element,
      props?: P,
    ): Disposer;
    /** 安排微任务挂载钩子。 */
    onMount(fn: () => void | CleanupFn): void;

    // ── HTML 声明式指令轨 ──
    /** 注册 HTML `q-scope="name"` 作用域工厂。 */
    scope(name: string, factory: ScopeFactory): void;
    /** 扫描并挂载指定根节点下的所有 `[q-scope]` 指令树（搭配 `<html data-qi-manual>` 使用）。 */
    mount(root?: Element | Document): Disposer;

    // ── 协议层 ──
    /** 默认 REST/JSON API 客户端实例。 */
    readonly api: ApiClient;
    /** 创建自定义基址、默认头或错误拦截的 REST/JSON 客户端。 */
    createApi(config?: ApiClientOptions): ApiClient;
    /** REST API 标准化错误类。 */
    readonly ApiError: ApiErrorConstructor;
    /** 订阅 qi-web WebSocket 实时 JSON 轨（支持 RFC 6902 Patch）。 */
    live<T = Record<string, unknown>>(url: string, opts?: LiveOptions<T>): LiveHandle<T>;
    /** 订阅 qi-web SSE 实时 JSON 轨。 */
    liveSSE<T = Record<string, unknown>>(url: string, opts?: LiveOptions<T>): LiveHandle<T>;
    /** AI 代理流式协议、工作流与富文本渲染命名空间。 */
    readonly ai: AiNamespace;
    /** 渐进 Markdown 与结构化图元/卡片富渲染器。 */
    rich(el: Element, markdown: string, actionUrl?: string): void;

    // ── 路由、主题与 UI 原语 ──
    /** 创建轻量前端路由器（支持 `history` / `hash` 模式与 `:param` 参数）。 */
    createRouter(opts?: RouterOptions): Router;
    /** 全局 Light / Dark / System 主题引擎。 */
    readonly theme: ThemeController;
    /** 用户显示偏好：显示币种与涨跌配色。 */
    readonly prefs: PrefsController;
    /** 启用开发期热重载客户端轮询。 */
    enableLiveReload(url?: string, intervalMs?: number): LiveReloadHandle;
    /** 检查页面与服务器版本是否一致（`<html data-qi-version-check>` 自动开启）。 */
    enableVersionCheck(url?: string, intervalMs?: number): VersionCheckHandle;
    /** 弹出非阻塞 Toast 提示条。 */
    toast(message: string, kind?: ToastKind, durationMs?: number): void;
    /** 弹出确认框，返回用户确认结果 Promise。 */
    confirm(message: string): Promise<boolean>;
    /** 创建响应式 Modal 开关控制器。 */
    createModal(initial?: boolean): ModalController;
    /** 客户端等比压缩图片为 JPEG DataURL（适用于截图/多模态上传）。 */
    compressImage(file: Blob, maxSide?: number, quality?: number): Promise<string>;
  }

  // ── 内置 Web Components 类型映射 ─────────────────────────────────

  export interface QiCardElement extends QiCustomElement {
    title: string;
    subtitle?: string;
  }

  export interface QiBadgeElement extends QiCustomElement {
    variant?: 'accent' | 'ok' | 'warn' | 'danger' | 'plain' | 'solid';
  }

  export interface QiModalElement extends QiCustomElement {
    open?: boolean;
    title: string;
  }

  export interface QiTabsElement extends QiCustomElement {
    value?: string;
    items?: Array<{ id: string; label: string }>;
  }

  export interface QiThemeToggleElement extends QiCustomElement {
    compact?: boolean;
  }

  export interface QiAgentMessageElement extends QiCustomElement {
    text?: string;
    steps?: AgentStep[];
    answer?: string;
    model?: string;
    streaming?: boolean;
    toolLabels?: ToolLabelMap;
    actionUrl?: string;
    defaultOpen?: boolean;
  }
}

declare const Qi: QiUI.QiFramework;
declare const qi: QiUI.QiFramework;

interface Window {
  /** QiUI 双模前端框架全局入口。 */
  Qi: QiUI.QiFramework;
  /** QiUI 全局别名。 */
  qi: QiUI.QiFramework;
  __qiAppLoaded?: boolean;
}

interface HTMLElementTagNameMap {
  'qi-card': QiUI.QiCardElement;
  'qi-badge': QiUI.QiBadgeElement;
  'qi-modal': QiUI.QiModalElement;
  'qi-tabs': QiUI.QiTabsElement;
  'qi-theme-toggle': QiUI.QiThemeToggleElement;
  'qi-agent-message': QiUI.QiAgentMessageElement;
}
