import { create } from "zustand";
import { invoke, Channel } from "@tauri-apps/api/core";
import { useCourseStore } from "./courseStore";
import type { CourseLearningSelection } from "../types/course";
import type {
  TaskEvent,
  LogEntry,
  LogLevel,
  CourseProgress,
  VideoProgressInfo,
} from "../types/task";

/** 日志上限，超过后截断前半部分 */
const MAX_LOGS = 5000;

/** 模块级全局事件通道与会话号：切页卸载 TaskPage 时不会断开后端事件流 */
let activeChannel: Channel<TaskEvent> | null = null;
let activeSessionId = 0;

/** 构造 videoProgress 的复合 key —— 多课程并发时同 jobId 不会互相覆盖 */
function videoProgressKey(courseId: string, jobId: string): string {
  return `${courseId}:${jobId}`;
}

/** 任务状态 */
interface TaskState {
  /** 是否正在运行 */
  isRunning: boolean;
  /** 是否已暂停 */
  isPaused: boolean;
  /** 各课程进度 (courseId -> CourseProgress) */
  courseProgress: Record<string, CourseProgress>;
  /** 各视频播放进度（key = `${courseId}:${jobId}`） */
  videoProgress: Record<string, VideoProgressInfo>;
  /** 日志列表 */
  logs: LogEntry[];
  /** 日志过滤级别 */
  logFilter: "all" | "info" | "warn" | "error";

  /** 启动课程任务（在 store 层持有 Channel，切页不丢进度与日志） */
  startTasks: (params: {
    courses: CourseLearningSelection[];
    speed: number;
    jobs: number;
    notopenAction: "retry" | "continue";
  }) => Promise<void>;
  /** 暂停任务 */
  pauseTasks: () => Promise<void>;
  /** 恢复任务 */
  resumeTasks: () => Promise<void>;
  /** 停止任务 */
  stopTasks: () => Promise<void>;
  /** 处理后端推送的任务事件 */
  handleTaskEvent: (event: TaskEvent) => void;
  /** 添加一条日志 */
  addLog: (level: LogLevel, message: string) => void;
  /** 设置日志过滤级别 */
  setLogFilter: (filter: "all" | "info" | "warn" | "error") => void;
  /** 清空日志 */
  clearLogs: () => void;
  /** 设置运行状态 */
  setRunning: (running: boolean) => void;
  /** 设置暂停状态 */
  setPaused: (paused: boolean) => void;
  /** 重置全部状态 */
  reset: () => void;
  /** 彻底清空任务状态 */
  clearAll: () => void;
}

export const useTaskStore = create<TaskState>((set, get) => ({
  isRunning: false,
  isPaused: false,
  courseProgress: {},
  videoProgress: {},
  logs: [],
  logFilter: "all",

  startTasks: async ({ courses, speed, jobs, notopenAction }) => {
    const { reset, setRunning, handleTaskEvent, addLog } = get();
    reset();
    setRunning(true);

    if (activeChannel) {
      activeChannel.onmessage = () => {};
      activeChannel = null;
    }
    activeSessionId += 1;
    const currentSession = activeSessionId;

    const channel = new Channel<TaskEvent>();
    channel.onmessage = (event: TaskEvent) => {
      if (currentSession !== activeSessionId) return;
      handleTaskEvent(event);
    };
    activeChannel = channel;

    try {
      await invoke("start_course_tasks", {
        channel,
        courses,
        speed,
        jobs,
        notopenAction,
      });
    } catch (e: unknown) {
      if (currentSession === activeSessionId) {
        const errorMsg = e instanceof Error ? e.message : String(e);
        addLog("error", `任务启动失败: ${errorMsg}`);
      }
    } finally {
      if (currentSession === activeSessionId) {
        activeChannel = null;
        set({ isRunning: false, isPaused: false, videoProgress: {} });
      }
    }
  },

  pauseTasks: async () => {
    const { setPaused, addLog } = get();
    try {
      await invoke("pause_tasks");
      setPaused(true);
      addLog("info", "任务已暂停");
    } catch (e: unknown) {
      const errorMsg = e instanceof Error ? e.message : String(e);
      addLog("error", `暂停失败: ${errorMsg}`);
    }
  },

  resumeTasks: async () => {
    const { setPaused, addLog } = get();
    try {
      await invoke("resume_tasks");
      setPaused(false);
      addLog("info", "任务已恢复");
    } catch (e: unknown) {
      const errorMsg = e instanceof Error ? e.message : String(e);
      addLog("error", `恢复失败: ${errorMsg}`);
    }
  },

  stopTasks: async () => {
    const { addLog } = get();
    try {
      await invoke("cancel_tasks");
      activeSessionId += 1;
      if (activeChannel) {
        activeChannel.onmessage = () => {};
        activeChannel = null;
      }
      set({ isRunning: false, isPaused: false, videoProgress: {} });
      addLog("warn", "任务已手动停止");
    } catch (e: unknown) {
      const errorMsg = e instanceof Error ? e.message : String(e);
      addLog("error", `停止失败: ${errorMsg}`);
    }
  },

  handleTaskEvent: (event: TaskEvent) => {
    const { addLog } = get();

    switch (event.type) {
      case "courseStarted": {
        set((state) => ({
          courseProgress: {
            ...state.courseProgress,
            [event.courseId]: {
              courseId: event.courseId,
              courseTitle: event.courseTitle,
              completedChapters: 0,
              totalChapters: event.totalChapters,
              completedJobs: 0,
              totalJobs: 0,
              status: "running",
            },
          },
        }));
        addLog(
          "info",
          `开始学习: ${event.courseTitle} (${event.totalChapters} 章节)`,
        );
        break;
      }

      case "courseCompleted": {
        set((state) => {
          const prev = state.courseProgress[event.courseId];
          if (!prev) return {};
          return {
            courseProgress: {
              ...state.courseProgress,
              [event.courseId]: {
                ...prev,
                status: "completed",
                completedChapters: prev.totalChapters,
                // 课程完成时把 jobs 也置满，避免兜底显示 99%
                completedJobs: Math.max(prev.completedJobs, prev.totalJobs),
              },
            },
          };
        });
        addLog("info", `课程完成: ${event.courseTitle}`);
        useCourseStore.getState().invalidateCourseTree(event.courseId);
        break;
      }

      case "courseError": {
        set((state) => {
          const prev = state.courseProgress[event.courseId];
          if (!prev) return {};
          return {
            courseProgress: {
              ...state.courseProgress,
              [event.courseId]: { ...prev, status: "error" },
            },
          };
        });
        addLog("error", `课程出错: ${event.courseTitle} - ${event.error}`);
        break;
      }

      case "chapterStarted": {
        // 累加 totalJobs 作为 jobCompleted 推进的分母
        set((state) => {
          const prev = state.courseProgress[event.courseId];
          if (!prev) return {};
          return {
            courseProgress: {
              ...state.courseProgress,
              [event.courseId]: {
                ...prev,
                totalJobs: prev.totalJobs + event.jobCount,
              },
            },
          };
        });
        addLog(
          "info",
          `章节开始: ${event.chapterTitle} (${event.jobCount} 个任务)`,
        );
        break;
      }

      case "chapterCompleted": {
        set((state) => {
          const prev = state.courseProgress[event.courseId];
          if (!prev) return {};
          return {
            courseProgress: {
              ...state.courseProgress,
              [event.courseId]: {
                ...prev,
                completedChapters: prev.completedChapters + 1,
              },
            },
          };
        });
        addLog("info", `章节完成: ${event.chapterTitle}`);
        useCourseStore.getState().invalidateCourseTree(event.courseId);
        break;
      }

      case "chapterSkipped": {
        set((state) => {
          const prev = state.courseProgress[event.courseId];
          if (!prev) return {};
          return {
            courseProgress: {
              ...state.courseProgress,
              [event.courseId]: {
                ...prev,
                completedChapters: prev.completedChapters + 1,
              },
            },
          };
        });
        addLog("warn", `章节跳过: ${event.chapterTitle} (${event.reason})`);
        break;
      }

      case "chapterRetrying": {
        addLog("warn", `章节重试: ${event.chapterTitle}`);
        break;
      }

      case "jobStarted": {
        addLog("info", `任务开始: ${event.jobName}`);
        break;
      }

      case "jobCompleted": {
        // 任务完成后移除对应的视频进度，同时累加 completedJobs 作为兜底进度推进
        // （后端某条路径漏 chapterCompleted 时仍能让 UI 进度向前走）
        set((state) => {
          const key = videoProgressKey(event.courseId, event.jobId);
          const { [key]: _removed, ...restVideoProgress } = state.videoProgress;
          const prev = state.courseProgress[event.courseId];
          if (!prev) return { videoProgress: restVideoProgress };
          return {
            videoProgress: restVideoProgress,
            courseProgress: {
              ...state.courseProgress,
              [event.courseId]: {
                ...prev,
                completedJobs: prev.completedJobs + 1,
              },
            },
          };
        });
        addLog("info", `任务完成: ${event.jobName}`);
        useCourseStore
          .getState()
          .markJobCompleted(event.courseId, event.chapterId, event.jobId);
        break;
      }

      case "jobSkipped": {
        set((state) => {
          const prev = state.courseProgress[event.courseId];
          if (!prev) return {};
          return {
            courseProgress: {
              ...state.courseProgress,
              [event.courseId]: {
                ...prev,
                completedJobs: prev.completedJobs + 1,
              },
            },
          };
        });
        addLog("warn", `任务跳过: ${event.jobName} (${event.reason})`);
        break;
      }

      case "jobFailed": {
        addLog("error", `任务失败: ${event.jobName} - ${event.error}`);
        break;
      }

      case "videoProgress": {
        set((state) => ({
          videoProgress: {
            ...state.videoProgress,
            [videoProgressKey(event.courseId, event.jobId)]: {
              courseId: event.courseId,
              jobId: event.jobId,
              jobName: event.jobName,
              currentTime: event.currentTime,
              totalDuration: event.totalDuration,
            },
          },
        }));
        break;
      }

      case "liveProgress": {
        set((state) => ({
          videoProgress: {
            ...state.videoProgress,
            [videoProgressKey(event.courseId, event.jobId)]: {
              courseId: event.courseId,
              jobId: event.jobId,
              jobName: event.jobName,
              currentTime: event.currentMinute,
              totalDuration: event.totalMinutes,
            },
          },
        }));
        break;
      }

      case "workQuestionAnswered": {
        addLog("info", `答题: ${event.questionTitle} -> ${event.answer}`);
        break;
      }

      case "workSubmitted": {
        addLog(
          "info",
          `作业提交: ${event.chapterTitle} (覆盖率: ${event.coverRate.toFixed(0)}%, ${event.submitted ? "已提交" : "已保存"})`,
        );
        break;
      }

      case "log": {
        addLog(event.level, event.message);
        break;
      }

      case "allTasksCompleted": {
        set({ isRunning: false });
        addLog("info", "所有课程学习任务已完成");
        break;
      }

      default: {
        // 后端新增事件类型时给出运行时告警，方便定位前后端契约漂移
        const unknown = event as { type?: string };
        addLog(
          "warn",
          `收到未知任务事件类型: ${unknown?.type ?? "<missing type>"}（前端未实现处理）`,
        );
        break;
      }
    }
  },

  addLog: (level: LogLevel, message: string) => {
    const timestamp = new Date().toLocaleTimeString("zh-CN", {
      hour12: false,
    });
    set((state) => {
      const newLogs = [...state.logs, { level, message, timestamp }];
      if (newLogs.length > MAX_LOGS) {
        return { logs: newLogs.slice(newLogs.length - MAX_LOGS) };
      }
      return { logs: newLogs };
    });
  },

  setLogFilter: (filter) => set({ logFilter: filter }),

  clearLogs: () => set({ logs: [] }),

  setRunning: (running) =>
    set((state) => ({
      isRunning: running,
      videoProgress: running ? state.videoProgress : {},
    })),

  setPaused: (paused) => set({ isPaused: paused }),

  reset: () =>
    set({
      isRunning: false,
      isPaused: false,
      courseProgress: {},
      videoProgress: {},
      logs: [],
    }),

  clearAll: () =>
    set({
      isRunning: false,
      isPaused: false,
      courseProgress: {},
      videoProgress: {},
      logs: [],
      logFilter: "all",
    }),
}));
