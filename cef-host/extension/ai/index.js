// Composes the shared AI views for extension pages and their CommonJS test callers.
import { accounts, modelPicker } from "./accounts.js";
import { agentActivity, agentControls, sitePermissions } from "./agent.js";
import {
  normalizeAgent,
  normalizeAttachments,
  normalizeContext,
  normalizeTabChoices,
  urlHost,
} from "./agent-state.js";
import { composer } from "./composer.js";
import { bind, createController } from "./controller.js";
import { conversationList, conversationSwitcher } from "./conversations.js";
import { h, reconcile } from "./dom.js";
import { FILE_LIMITS, checkAttachFile, fileKind } from "./files.js";
import { mcpView } from "./mcp.js";
import {
  MCP,
  MCP_PRESETS,
  MCP_WARNING,
  filterMcpName,
  isSafeAuthUrl,
  mcpMenuItems,
  mcpNameProblem,
  mcpPresetMatches,
  mcpStatusDot,
  mcpUrlProblem,
  normalizeMcp,
  normalizeMcpUrl,
  parseCommandLine,
  parseNameValueLines,
  uniqueMcpName,
} from "./mcp-state.js";
import { memoryView } from "./memory.js";
import { MEMORY, memorySourceTarget, normalizeMemory } from "./memory-state.js";
import { messageList } from "./messages.js";
import {
  PROJECT_COLORS,
  PROJECT_ICONS,
  offeredProjects,
  paintProjectMark,
  projectLabel,
  projectLook,
  projects,
} from "./projects.js";
import { queueView } from "./queue.js";
import { QUEUE, normalizeQueue } from "./queue-state.js";
import {
  DELETE_HOME_QUESTION,
  ROUTINE,
  ROUTINE_STATUS,
  WEEKDAY_NAMES,
  describeSchedule,
  formatClock,
  normalizeRoutines,
  normalizeSchedule,
} from "./routines-state.js";
import { classifyInput, runSearch } from "./search.js";
import { LIMITS, MENU_SEARCH_FROM, PROVIDERS, SEARCH_DELAY_MS, providerName } from "./shared.js";
import { skillsView } from "./skills.js";
import { SKILL, normalizeSkills, parseSkillImport, skillNameProblem } from "./skills-state.js";
import {
  activeSubagent,
  archivedActive,
  canEdit,
  isConnected,
  isSubagent,
  migrationFailure,
  migrationRunning,
  newConversationCommand,
  newRuntime,
  normalizeAi,
  normalizeMigration,
  oldShapeConversation,
  providerInfo,
  readFinalConfirm,
  started,
  unmovedActive,
  unmovedConversation,
  v1Draft,
  v1Session,
} from "./state.js";
import { statusBar, subagentNotice, unmovedNotice } from "./status.js";
import { SESSION_STATUS, TASK_STATUS, normalizeTasks } from "./tasks-state.js";

const api = {
  PROVIDERS, LIMITS, providerName, normalizeAi, providerInfo, isConnected,
  createController, bind, h, reconcile, canEdit, memorySourceTarget, SEARCH_DELAY_MS, MENU_SEARCH_FROM,
  v1Session, v1Draft, usesNewRuntime: newRuntime, newConversationCommand, readFinalConfirm, started, archivedActive, normalizeQueue, queueView, QUEUE,
  normalizeMigration, migrationRunning, unmovedConversation, oldShapeConversation, unmovedActive,
  migrationFailure, unmovedNotice, isSubagent, activeSubagent, subagentNotice,
  statusBar, accounts, modelPicker, messageList, composer, conversationList,
  agentControls, agentActivity, sitePermissions, memoryView, normalizeMemory, MEMORY, skillsView, normalizeSkills,
  mcpView, normalizeMcp, mcpUrlProblem, mcpNameProblem, filterMcpName, uniqueMcpName, isSafeAuthUrl,
  parseCommandLine, parseNameValueLines, mcpMenuItems, mcpStatusDot, mcpPresetMatches, normalizeMcpUrl,
  MCP, MCP_PRESETS, MCP_WARNING, parseSkillImport, skillNameProblem, SKILL, normalizeAgent, normalizeContext,
  checkAttachFile, fileKind, FILE_LIMITS, normalizeTabChoices, normalizeAttachments, urlHost,
  conversationSwitcher, projects, offeredProjects, projectLabel, projectLook, paintProjectMark,
  PROJECT_ICONS, PROJECT_COLORS,
  classifyInput, runSearch, normalizeTasks, TASK_STATUS, SESSION_STATUS,
  normalizeRoutines, normalizeSchedule, describeSchedule, formatClock, ROUTINE, ROUTINE_STATUS, WEEKDAY_NAMES, DELETE_HOME_QUESTION,
};

globalThis.NaruAiView = api;

export default api;
