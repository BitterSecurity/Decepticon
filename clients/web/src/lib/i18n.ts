/**
 * Lightweight dashboard localization (default: Simplified Chinese).
 *
 * English source strings double as dictionary keys so untranslated text falls
 * back to the original wording. No runtime dependency, no API/data changes.
 */

export type Locale = "zh-CN" | "en";

export const DEFAULT_LOCALE: Locale = "zh-CN";

const zhCN: Record<string, string> = {
  // ── Layout / metadata ────────────────────────────────────────────
  "Decepticon — Autonomous Red Team Platform": "Decepticon — 自主红队平台",
  "AI-powered autonomous red team testing framework with real-time attack monitoring and vulnerability management.":
    "AI 驱动的自主红队测试框架，提供实时攻击监控与漏洞管理。",
  "Autonomous Red Team Platform": "自主红队平台",
  "Online": "在线",
  "Local Mode": "本地模式",
  "Notifications": "通知",

  // ── Navigation ───────────────────────────────────────────────────
  "Dashboard": "仪表盘",
  "Engagements": "行动",
  "Live": "实时",
  "Plan": "规划",
  "Timeline": "时间线",
  "Documents": "文档",
  "Findings": "发现",
  "Attack Graph": "攻击图谱",
  "Settings": "设置",
  "Engagement": "行动",
  "Select engagement...": "选择行动...",
  "No engagements": "暂无行动",
  "(select engagement first)": "（请先选择行动）",
  "Collapse sidebar": "收起侧栏",
  "Expand sidebar": "展开侧栏",

  // ── Dashboard ────────────────────────────────────────────────────
  "Overview of your security testing operations": "安全测试运营概览",
  "Active Engagements": "活跃行动",
  "Total Findings": "发现总数",
  "Critical Vulnerabilities": "严重漏洞",
  "Defenses Verified": "已验证防御",
  "Severity Distribution": "严重级别分布",
  "Findings breakdown by severity level": "按严重级别统计发现",
  "Failed to load dashboard data": "加载仪表盘数据失败",
  "Recent Engagements": "最近行动",
  "Your latest red team operations": "最新红队行动",
  "View all": "查看全部",
  "No engagements yet": "暂无行动",
  "Latest Findings": "最新发现",
  "Recently discovered vulnerabilities": "最近发现的漏洞",
  "No findings yet": "暂无发现",

  // ── Severity / status / role labels ──────────────────────────────
  "critical": "严重",
  "high": "高危",
  "medium": "中危",
  "low": "低危",
  "informational": "信息",
  "info": "信息",
  "unspecified": "未指定",
  "draft": "草稿",
  "planning": "规划中",
  "running": "进行中",
  "completed": "已完成",
  "failed": "失败",
  "pending": "待处理",
  "in-progress": "进行中",
  "in_progress": "进行中",
  "blocked": "已阻塞",
  "cancelled": "已取消",
  "verified": "已验证",
  "false_positive": "误报",
  "unverified": "未验证",
  "complete": "已完成",
  "partial": "部分完成",
  "Orchestrator": "编排器",
  "Planning": "规划",
  "plan": "规划",
  "red": "红队",
  "blue": "蓝队",
  "Info": "信息",
  "objectives": "个目标",
  "Reconnaissance": "侦察",
  "Exploitation": "利用",
  "Post-Exploitation": "后渗透",
  "Analysis": "分析",
  "Domain Specialist": "领域专家",
  "Vulnerability Research": "漏洞研究",
  "Uncategorized": "未分类",

  // ── Engagements ──────────────────────────────────────────────────
  "Manage your red team testing operations": "管理红队测试行动",
  "New Engagement": "新建行动",
  "All Engagements": "全部行动",
  "A list of all your security testing engagements": "所有安全测试行动列表",
  "No engagements yet. Click \"New Engagement\" to create one.":
    "暂无行动。点击“新建行动”创建。",
  "Name": "名称",
  "Target": "目标",
  "Status": "状态",
  "Created": "创建时间",
  "Configure a new red team testing operation (DAST)": "配置新的红队测试行动（DAST）",
  "Name must be 3-64 chars, lowercase letters / digits with internal hyphens only":
    "名称长度需为 3-64 个字符，仅可使用小写字母、数字及内部连字符",
  "Enter one target and authorization reference, then confirm authorization":
    "请填写一个目标和授权编号，然后确认授权",
  "Failed to create engagement": "创建行动失败",
  "Unknown error": "未知错误",
  "Engagement Details": "行动详情",
  "Engagement Name": "行动名称",
  "e.g., q2-security-assessment": "例如：q2-security-assessment",
  "Used as the workspace folder name — 3-64 chars, lowercase letters / digits with internal hyphens":
    "用作工作区文件夹名称 — 3-64 个字符，仅可使用小写字母、数字及内部连字符",
  "Starting mode": "启动模式",
  "Red": "红队",
  "Blue": "蓝队",
  "Plan opens Soundwave for deeper planning. Red starts from the authorized target. Blue needs a connected local sensor.":
    "规划模式会打开 Soundwave 进行深入规划。红队模式从已授权目标开始。蓝队模式需要已连接的本地传感器。",
  "Target Configuration": "目标配置",
  "Web URL": "Web 地址",
  "IP Range": "IP 范围",
  "Target URL": "目标 URL",
  "The web application URL to test": "待测试的 Web 应用 URL",
  "One IP address or CIDR range to scan": "待扫描的单个 IP 地址或 CIDR 范围",
  "Authorization": "授权",
  "Authorization reference": "授权编号",
  "e.g., signed engagement agreement ID": "例如：已签署的行动协议编号",
  "I confirm I am authorized to test exactly the declared target. This does not authorize adjacent assets, destructive testing, DoS, social engineering, uncontrolled data mutation, or scope expansion.":
    "我确认已获授权，仅测试所声明的目标。此授权不涵盖相邻资产、破坏性测试、DoS、社会工程、不受控的数据变更或范围扩展。",
  "Cancel": "取消",
  "Create Engagement": "创建行动",

  // ── Engagement layout / modes ────────────────────────────────────
  "Run mode": "运行模式",
  "Soundwave planning": "Soundwave 规划中",
  "Authorized testing": "已授权测试",
  "Defensive investigation": "防御调查",
  "No enforced scope — declare targets to enable Red": "未强制执行范围 — 声明目标以启用红队",
  "Wait for the current agent run to finish before switching modes.":
    "请等待当前智能体运行结束后再切换模式。",
  "No enforced engagement scope: create the engagement with targets, or import plan/roe.json with /scope import <file> --confirm.":
    "未强制执行行动范围：请携带目标创建行动，或使用 /scope import <file> --confirm 导入 plan/roe.json。",
  "Blue needs a connected local sensor. Start it from the host CLI with /blue up.":
    "蓝队模式需要已连接的本地传感器。请在宿主机 CLI 中执行 /blue up 启动。",
  "Mode switch failed": "模式切换失败",

  // ── Engagement overview ──────────────────────────────────────────
  "Objectives": "目标",
  "{count} completed": "{count} 个已完成",
  "{count} critical": "{count} 个严重",
  "nodes discovered": "个已发现节点",
  "Progress": "进度",
  "{completed}/{total} objectives resolved": "{completed}/{total} 个目标已解决",
  "Export JSON": "导出 JSON",
  "Export Markdown": "导出 Markdown",
  "Recent Findings": "最近发现",
  "No findings yet — run the engagement to discover vulnerabilities":
    "暂无发现 — 运行行动以发现漏洞",

  // ── Plan ─────────────────────────────────────────────────────────
  "Engagement planning documents": "行动规划文档",
  "No plan documents yet": "暂无规划文档",
  "Start the engagement from the Live tab — Soundwave will generate planning documents.":
    "从实时标签页启动行动 — Soundwave 将生成规划文档。",
  "Engagement documents": "行动文档",
  "Select a document": "选择文档",
  "Select a document from the sidebar": "从侧边栏选择文档",
  "OPPLAN": "OPPLAN",
  "Operations Plan": "行动预案",
  "ROE": "ROE",
  "Rules of Engagement": "交战规则",
  "Threat Profile": "威胁画像",
  "Adversary Persona and TTPs": "对手画像与 TTP",
  "CONOPS": "CONOPS",
  "Concept of Operations": "作战概念",
  "Deconfliction": "去冲突",
  "Deconfliction Plan": "去冲突计划",
  "Contacts": "联系人",
  "Contact and Escalation Plan": "联系与上报计划",
  "Data Handling": "数据处理",
  "Evidence Retention and Custody": "证据留存与保管",
  "Abort Plan": "中止计划",
  "Emergency Halt Conditions": "紧急停止条件",
  "Cleanup Plan": "清理计划",
  "Artifact Removal Plan": "产物清理计划",
  "{completed}/{total} objectives": "{completed}/{total} 个目标",
  "{count} passed": "已通过 {count}",
  "{count} blocked": "已阻塞 {count}",
  "{count} remaining": "剩余 {count}",
  "ID": "编号",
  "Title": "标题",
  "Phase": "阶段",
  "OPSEC": "行动保密",
  "Methodology": "方法论",
  "Executive Summary": "执行摘要",
  "Threat Actors": "威胁行为者",
  "Actor": "行为者",
  "Sophistication": "熟练度",
  "Motivation": "动机",
  "Key TTPs": "关键 TTP",
  "Attack Narrative": "攻击叙述",
  "Kill Chain": "杀伤链",
  "Description": "描述",
  "Tools": "工具",
  "Duration": "持续时间",
  "Success Criteria": "成功标准",
  "Communication Plan": "沟通计划",
  "Client": "客户",
  "Type": "类型",
  "Start Date": "开始日期",
  "End Date": "结束日期",
  "Testing Window": "测试窗口",
  "Version": "版本",
  "In Scope": "范围内",
  "Notes": "备注",
  "Out of Scope": "范围外",
  "Prohibited Actions": "禁止操作",
  "Permitted Actions": "允许操作",
  "Escalation Contacts": "上报联系人",
  "Role": "角色",
  "Channel": "渠道",
  "Available": "可联系时间",
  "Incident Procedure": "事件处理流程",
  "Cleanup": "清理",
  "Cleanup Required": "需要清理",
  "Yes": "是",
  "No": "否",
  "SOC Contact": "SOC 联系人",
  "Deconfliction Code": "去冲突代码",
  "Red Team Identifiers": "红队标识",
  "Value": "值",
  "Notification Procedure": "通知流程",
  "Not specified": "未指定",
  "None": "无",
  "loud": "高调",
  "standard": "标准",
  "careful": "谨慎",
  "quiet": "静默",
  "silent": "隐匿",

  // ── Timeline ─────────────────────────────────────────────────────
  "Engagement created": "行动已创建",
  "ROE created": "ROE 已创建",
  "CONOPS created": "CONOPS 已创建",
  "DECONFLICTION created": "DECONFLICTION 已创建",
  "OPPLAN created": "OPPLAN 已创建",
  "No description available.": "暂无描述。",
  "No evidence recorded.": "暂无证据记录。",
  "Close": "关闭",
  "{count} events": "{count} 条事件",
  "No activity recorded yet": "暂无活动记录",

  // ── Documents ────────────────────────────────────────────────────
  "Engagement workspace files": "行动工作区文件",
  "No workspace files found": "未找到工作区文件",
  "Start an engagement from the Live tab to generate documents":
    "从实时标签页启动行动以生成文档",
  "{totalFiles} files in {folders} folders": "{folders} 个文件夹中共 {totalFiles} 个文件",
  "Select a file": "选择文件",
  "Select a file from the sidebar": "从侧边栏选择文件",
  "Recon": "侦察",
  "Exploit": "利用",
  "Post-Exploit": "后渗透",
  "Report": "报告",

  // ── Findings ─────────────────────────────────────────────────────
  "Back to findings": "返回发现列表",
  "CVSS Vector": "CVSS 向量",
  "Verification Rationale": "验证依据",
  "Attack Vector": "攻击向量",
  "Evidence": "证据",
  "Affected Assets": "受影响资产",
  "Remediation": "修复建议",
  "Vulnerabilities discovered in this engagement": "本次行动中发现的漏洞",
  "Filter severity": "按严重级别筛选",
  "All severities": "全部级别",
  "Critical": "严重",
  "High": "高危",
  "Medium": "中危",
  "Low": "低危",
  "Informational": "信息",
  "Unspecified": "未指定",
  "No findings yet.": "暂无发现。",
  "Severity": "严重级别",
  "CVSS": "CVSS",
  "Assets": "资产",
  "report: {status}": "报告：{status}",
  "Discovered vulnerabilities across all engagements": "所有行动中发现的漏洞",
  "No completed engagements yet.": "暂无已完成的行动。",
  "Complete an engagement to see findings here.": "完成行动后即可在此查看发现。",
  "Click to view findings": "点击查看发现",

  // ── Attack Graph ─────────────────────────────────────────────────
  "Visualize attack paths and knowledge graph from Neo4j":
    "可视化 Neo4j 中的攻击路径与知识图谱",
  "No engagements found.": "未找到行动。",
  "Create an engagement to start building an attack graph.":
    "创建行动以开始构建攻击图谱。",
  "No graph data available.": "暂无图谱数据。",
  "Run an engagement to populate the knowledge graph.":
    "运行行动以填充知识图谱。",
  "{nodes} nodes / {edges} edges": "{nodes} 个节点 / {edges} 条边",
  "Node": "节点",
  "Unknown": "未知",
  "Host": "主机",
  "Service": "服务",
  "Vulnerability": "漏洞",
  "CVE": "CVE",
  "User": "用户",
  "Credential": "凭据",
  "Finding": "发现",
  "AttackPath": "攻击路径",

  // ── Settings ─────────────────────────────────────────────────────
  "System status and configuration": "系统状态与配置",
  "System Health": "系统健康",
  "Infrastructure component status": "基础设施组件状态",
  "Checking...": "检查中...",
  "Connected": "已连接",
  "Unreachable": "无法连接",
  "Health API failed": "健康检查 API 失败",
  "Agents request failed": "智能体请求失败",
  "Engagements request failed": "行动请求失败",
  "Engagement Statistics": "行动统计",
  "Total": "总计",
  "Completed": "已完成",
  "Draft": "草稿",
  "Agent Registry": "智能体注册表",
  "{count} agents registered": "已注册 {count} 个智能体",
  "Configuration": "配置",
  "Read-only system configuration": "只读系统配置",
  "Edition": "版本",
  "Open Source (OSS)": "开源版（OSS）",
  "LangGraph API (browser)": "LangGraph API（浏览器）",
  "Model Profile": "模型配置",
  "eco (per-agent tier)": "eco（按智能体分级）",
  "C2 Framework": "C2 框架",
  "API ready": "API 就绪",
  "API ready ({version})": "API 就绪（{version}）",
  "Database ready": "数据库就绪",
  "Database ready ({versions})": "数据库就绪（{versions}）",

  // ── Error / loading ──────────────────────────────────────────────
  "Dashboard Error": "仪表盘错误",
  "Failed to load this page.": "页面加载失败。",
  "Try again": "重试",
  "Go home": "返回首页",
  "Loading dashboard...": "正在加载仪表盘...",
  "Something went wrong": "出错了",
  "An unexpected error occurred.": "发生了意外错误。",
  "Digest:": "摘要：",
  "Loading...": "正在加载...",

  // ── Command palette ──────────────────────────────────────────────
  "Go to Dashboard": "前往仪表盘",
  "Go to Engagements": "前往行动",
  "Go to Settings": "前往设置",
  "Go to Attack Graph": "前往攻击图谱",
  "Go to Live Terminal": "前往实时终端",
  "Go to Plan": "前往规划",
  "Go to Timeline": "前往时间线",
  "Go to Documents": "前往文档",
  "Go to Findings": "前往发现",
  "Go to Engagement Graph": "前往行动图谱",
  "Export Engagement (JSON)": "导出行动（JSON）",
  "Export Engagement (Markdown)": "导出行动（Markdown）",
  "Navigation": "导航",
  "Actions": "操作",
  "Type a command...": "输入命令...",
  "No commands found": "未找到命令",
  "↑↓ navigate": "↑↓ 导航",
  "↵ select": "↵ 选择",
  "esc close": "esc 关闭",

  // ── Streaming / live feed / approval ─────────────────────────────
  "Idle": "空闲",
  "Processing": "处理中",
  "just now": "刚刚",
  "{seconds}s ago": "{seconds} 秒前",
  "{minutes}m ago": "{minutes} 分钟前",
  "{hours}h ago": "{hours} 小时前",
  "Close agent detail panel": "关闭智能体详情面板",
  "{count} event": "{count} 条事件",
  "Recent Activity": "最近活动",
  "Decepticon coordinates sub-agents via task() delegation.":
    "Decepticon 通过 task() 委派协调子智能体。",
  "Activity appears on the sub-agent nodes, not here.":
    "活动显示在子智能体节点上，而非此处。",
  "Click a sub-agent node in the graph to see its activity.":
    "点击图谱中的子智能体节点查看其活动。",
  "No activity yet": "暂无活动",
  "Latest Message": "最新消息",
  "Result:": "结果：",
  "unknown": "未知",
  "tool": "工具",
  "Started": "已开始",
  "Awaiting input": "等待输入",
  "Redirect args must be valid JSON": "重定向参数必须是有效的 JSON",
  "Failed to submit decision": "提交决策失败",
  "Network error": "网络错误",
  "Approval required": "需要审批",
  "Tool": "工具",
  "Arguments (redacted)": "参数（已脱敏）",
  "Operator note": "操作员备注",
  "Optional note…": "可选备注…",
  "Redirect arguments (JSON)": "重定向参数（JSON）",
  "Redirect args as JSON, e.g. {\"cmd\": \"ls -la\"}":
    "重定向参数 JSON，例如 {\"cmd\": \"ls -la\"}",
  "Allow": "允许",
  "Deny": "拒绝",
  "Redirect": "重定向",
  "now": "刚刚",
  "{name} started": "{name} 已开始",
  "{name} completed": "{name} 已完成",
  "done": "完成",
  "error": "错误",
  "waiting": "等待中",
  "awaiting input": "等待输入",
  "collapse": "收起",
  "expand": "展开",
  "background task": "后台任务",
  "exited {code}": "退出码 {code}",
  "finished": "已结束",
  "Engagement planning complete — Decepticon will continue":
    "行动规划完成 — Decepticon 将继续执行",
  "Planning draft ready for review in Interview":
    "规划草稿已就绪，可在访谈中审阅",
  "Engagement Status": "行动状态",
  "Workspace Files": "工作区文件",
  "+{count} more": "还有 {count} 个",
  "Use the terminal to start the engagement": "使用终端启动行动",
  "Activity Feed": "活动流",
  "{count} running": "{count} 个运行中",
  "{count} done": "{count} 个已完成",
  "Passed": "已通过",
  "Blocked": "已阻塞",
  "Running": "运行中",
  "Pending": "待处理",
  "Cancelled": "已取消",
  "Loading OPPLAN…": "正在加载 OPPLAN…",
  "No OPPLAN objectives": "暂无 OPPLAN 目标",
  "{resolved}/{total} objectives": "{resolved}/{total} 个目标",

  // ── Terminal ─────────────────────────────────────────────────────
  "Connecting...": "连接中...",
  "Reconnecting...": "重连中...",
  "Disconnected": "已断开",
  "Connection Error": "连接错误",
  "Session ended. Press Enter to start a new session.":
    "会话已结束。按回车启动新会话。",
  "Connection failed. Press Enter to retry.": "连接失败。按回车重试。",

  // ── Agents / graph ───────────────────────────────────────────────
  "Main orchestrator — commands the full kill chain":
    "主编排器 — 指挥完整杀伤链",
  "Socratic interview — generates the engagement plan":
    "苏格拉底式访谈 — 生成行动规划",
  "Autonomous bootstrap — plans one declared authorized target":
    "自主引导 — 为单个已声明的授权目标制定计划",
  "Reconnaissance — port scanning, service enumeration":
    "侦察 — 端口扫描、服务枚举",
  "Vulnerability scanning — CVE detection, fingerprinting":
    "漏洞扫描 — CVE 检测、指纹识别",
  "Initial access — exploit development and execution":
    "初始访问 — 漏洞利用开发与执行",
  "PoC development — proof-of-concept exploit crafting":
    "PoC 开发 — 概念验证利用构造",
  "Persistence, lateral movement, privilege escalation":
    "持久化、横向移动、权限提升",
  "Vulnerability research orchestrator — five-stage pipeline":
    "漏洞研究编排器 — 五阶段流水线",
  "Deep vulnerability analysis — SSRF, SQLi, XSS chains":
    "深度漏洞分析 — SSRF、SQLi、XSS 链",
  "Active Directory — BloodHound, Kerberos, ADCS attacks":
    "Active Directory — BloodHound、Kerberos、ADCS 攻击",
  "Cloud security — AWS IAM, K8s, Terraform, metadata":
    "云安全 — AWS IAM、K8s、Terraform、元数据",
  "Smart contract security — Solidity, Slither, Foundry":
    "智能合约安全 — Solidity、Slither、Foundry",
  "Binary analysis — strings, packers, ROP, symbols":
    "二进制分析 — strings、加壳、ROP、符号",
  "Vulnerability detection — pattern matching, triage":
    "漏洞检测 — 模式匹配、分诊",
  "Vulnerability verification — confirms exploitability":
    "漏洞验证 — 确认可利用性",
  "Patch proposal — generates and tests fixes":
    "补丁建议 — 生成并测试修复",
  "Fit to view": "适应视图",
  "Waiting:": "等待：",
  "PERMISSION": "权限",
  "WAITING": "等待中",

  // ── Theme / misc ─────────────────────────────────────────────────
  "Toggle theme": "切换主题",
  "Switch to light mode": "切换到浅色模式",
  "Switch to dark mode": "切换到深色模式",
  "No content available.": "暂无内容。",
  "Contact Details": "联系信息",
  "Retain Days": "保留天数",
  "Enabled": "已启用",
  "Contact details": "联系信息",
  "Retain days": "保留天数",

  // ── API validation errors ────────────────────────────────────────
  "Agents request failed (HTTP {status})": "智能体请求失败（HTTP {status}）",
  "Engagements request failed (HTTP {status})": "行动请求失败（HTTP {status}）",
  "Agents returned invalid JSON": "智能体接口返回了无效的 JSON",
  "Engagements returned invalid JSON": "行动接口返回了无效的 JSON",
  "Agents returned an invalid response": "智能体接口返回了无效响应",
  "Engagements returned an invalid response": "行动接口返回了无效响应",
  "Agents returned invalid records": "智能体接口返回了无效记录",
  "Engagements returned invalid records": "行动接口返回了无效记录",
};

export function t(key: string, vars?: Record<string, string | number>): string {
  let text = zhCN[key] ?? key;
  if (vars) {
    for (const [name, value] of Object.entries(vars)) {
      text = text.replaceAll(`{${name}}`, String(value));
    }
  }
  return text;
}

export function hasTranslation(key: string): boolean {
  return key in zhCN;
}

/** Translate a status value from the API, falling back to the raw value. */
export function statusLabel(status: string): string {
  return t(status);
}

/** Translate a severity value from the API, falling back to the raw value. */
export function severityLabel(severity: string): string {
  return t(severity);
}

/** Translate an agent role, falling back to the raw value. */
export function roleLabel(role: string): string {
  return t(role);
}

/** Translate a Graph node type, falling back to the raw value. */
export function nodeTypeLabel(nodeType: string): string {
  return t(nodeType);
}
