/*
 * The views the app loads the first time one is shown, not with the app
 * (#169, "split by route"): a session, a new session, chat, files,
 * terminals, a screen, an app, and the login and setup pages. The boot chunk
 * keeps the shell and the session list, the home; on a weak link every byte
 * of it is part of the wait on a cold start, and of the first load after a
 * release, which rehashes it. Their files are fetched ahead of use once the
 * first page is drawn (`view-prefetch.ts`), so opening one does not wait on
 * the network either: the build finds every module a `lazyView`
 * here or in `router.tsx` loads, so a view added to either needs no list.
 *
 * Routes (`router.tsx`) and split panes (`secondary-pane.tsx`) both take them
 * from here. `lazyView` probes failed chunk loads with `cache: "no-store"` to
 * distinguish a stale deployment from an offline or server error, auto-navigates
 * top-level routes only when no unsaved state is registered, and otherwise
 * shows an update card (for stale chunks) or retryable error card (for network
 * failures). The build fails if one of these modules ends up in a boot chunk
 * again (`ON_DEMAND` in `vite.config.ts`).
 */
import { lazyView } from "@/components/lazy-boundary";

const sessionDetail = () => import("@/features/sessions/session-detail");
const newSession = () => import("@/features/sessions/new-session-view");
const apiChat = () => import("@/features/chat/api-chat-view");
const files = () => import("@/features/files/files-view");

export const SessionDetail = lazyView(sessionDetail, "SessionDetail");
export const SessionDetailInner = lazyView(sessionDetail, "SessionDetailInner");
export const SubagentDetail = lazyView(() => import("@/features/sessions/subagent-view"), "SubagentDetail");
export const NewSessionRoute = lazyView(newSession, "NewSessionRoute");
export const NewSessionView = lazyView(newSession, "NewSessionView");
export const ChatHome = lazyView(() => import("@/features/chat/chat-home"), "ChatHome");
export const ClaudeChatView = lazyView(() => import("@/features/chat/claude-chat-view"), "ClaudeChatView");
export const CodexChatView = lazyView(() => import("@/features/chat/claude-chat-view"), "CodexChatView");
export const ApiChatView = lazyView(apiChat, "ApiChatView");
export const ApiChatViewInner = lazyView(apiChat, "ApiChatViewInner");
export const FilesView = lazyView(files, "FilesView");
export const FilesBrowser = lazyView(files, "FilesBrowser");
export const TerminalsView = lazyView(() => import("@/features/terminals/terminals-view"), "TerminalsView");
export const ScreenView = lazyView(() => import("@/features/screens/screen-view"), "ScreenView");
export const AppView = lazyView(() => import("@/features/apps/app-view"), "AppView");
export const LoginView = lazyView(() => import("@/features/auth/login-view"), "LoginView");
export const SetupView = lazyView(() => import("@/features/auth/setup-view"), "SetupView");
/** In a dialog of a session, which says what went wrong by itself: never a reload of the page under it. */
export const MessageDialogForm = lazyView(() => import("@/features/schedule/editor/message-editor"), "MessageDialogForm", { autoReload: false });
