import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";
import {
  LOCKED_CHAPTER_JOB_ID,
  type Course,
  type CourseLearningSelection,
  type CourseSelectionTree,
  type CourseType,
  type FlatCourseJob,
  type JobType,
} from "../types/course";

/** 课程状态 */
interface CourseState {
  /** 课程列表 */
  courses: Course[];
  /** 已配置任务的课程 ID 集合 */
  selectedCourseIds: string[];
  /** 当前任务选择页课程 */
  activeCourseId: string | null;
  /** 课程类型筛选 */
  courseTypeFilter: CourseType;
  /** 课程内容缓存 */
  courseTrees: Record<string, CourseSelectionTree>;
  /** 课程内容加载状态 */
  treeLoadingIds: string[];
  /** 已选中的课程章节/任务 */
  learningSelections: Record<string, CourseLearningSelection>;
  /** 是否加载中 */
  isLoading: boolean;
  /** 错误信息 */
  error: string | null;
  /** 获取课程列表 */
  fetchCourses: () => Promise<void>;
  /** 获取课程内容树 */
  fetchCourseTree: (course: Course) => Promise<CourseSelectionTree | null>;
  /** 激活当前课程并确保任务树已加载 */
  activateCourse: (course: Course) => Promise<void>;
  /** 设置当前任务选择页课程 */
  setActiveCourseId: (courseId: string | null) => void;
  /** 设置课程类型筛选 */
  setCourseTypeFilter: (courseType: CourseType) => void;
  /** 切换章节整体选择 */
  togglePointSelection: (course: Course, pointId: string, checked: boolean) => void;
  /** 切换任务点选择 */
  toggleJobSelection: (
    course: Course,
    pointId: string,
    jobId: string,
    checked: boolean,
  ) => void;
  /** 按任务类型快捷选择 */
  selectJobsByType: (course: Course, types: JobType[]) => void;
  /** 默认选中课程全部任务 */
  selectAllJobsForCourse: (course: Course) => void;
  /** 按范围批量更新任务点选择 */
  batchUpdateJobsForCourse: (
    course: Course,
    jobs: FlatCourseJob[],
    mode: "select" | "invert" | "clear",
  ) => void;
  /** 获取课程扁平任务列表 */
  getFlatJobsForCourse: (courseId: string) => FlatCourseJob[];
  /** 获取已选课程的学习范围 */
  getSelectedLearningSelections: () => CourseLearningSelection[];
  /** 标记单个任务点已完成并同步更新缓存与待选范围 */
  markJobCompleted: (courseId: string, pointId: string, jobId: string) => void;
  /** 使指定课程的内容树缓存失效，确保后续重新拉取最新解锁/完成状态 */
  invalidateCourseTree: (courseId: string) => void;
  /** 重置课程相关状态 */
  reset: () => void;
}

function ensureSelection(
  state: CourseState,
  course: Course,
): CourseLearningSelection {
  return (
    state.learningSelections[course.id] ?? {
      courseId: course.courseId,
      clazzId: course.clazzId,
      cpi: course.cpi,
      title: course.title,
      selectedPoints: [],
    }
  );
}

function buildSelectionFromTree(
  course: Course,
  tree: CourseSelectionTree,
  types: JobType[] = [],
): CourseLearningSelection {
  return {
    courseId: course.courseId,
    clazzId: course.clazzId,
    cpi: course.cpi,
    title: course.title,
    selectedPoints: tree.points
      .map((point) => {
        if (point.jobs.length === 0 && point.needUnlock && !point.hasFinished) {
          return {
            pointId: point.id,
            selectedJobIds: [LOCKED_CHAPTER_JOB_ID],
            selectedJobTypes: types.length > 0 ? [...types] : undefined,
          };
        }
        const selectedJobIds = point.jobs
          .filter(
            (job) =>
              !job.isCompleted &&
              (types.length === 0 || types.includes(job.jobType)),
          )
          .map((job) => job.id);
        return {
          pointId: point.id,
          selectedJobIds,
        };
      })
      .filter((point) => point.selectedJobIds.length > 0),
  };
}

function syncSelectedCourseIds(
  selectedCourseIds: string[],
  courseId: string,
  selectedPointsLength: number,
): string[] {
  if (selectedPointsLength > 0) {
    return selectedCourseIds.includes(courseId)
      ? selectedCourseIds
      : [...selectedCourseIds, courseId];
  }

  return selectedCourseIds.filter((id) => id !== courseId);
}

function buildSelectionStateUpdate(
  state: CourseState,
  course: Course,
  selection: CourseLearningSelection,
) {
  return {
    learningSelections: {
      ...state.learningSelections,
      [course.id]: selection,
    },
    selectedCourseIds: syncSelectedCourseIds(
      state.selectedCourseIds,
      course.id,
      selection.selectedPoints.length,
    ),
  };
}

function buildSelectedPointsFromMap(
  tree: CourseSelectionTree | undefined,
  pointJobMap: Map<string, Set<string>>,
  prevJobTypesMap?: Map<string, JobType[] | undefined>,
): CourseLearningSelection["selectedPoints"] {
  if (!tree) {
    return Array.from(pointJobMap.entries()).map(([pointId, selectedJobIds]) => ({
      pointId,
      selectedJobIds: Array.from(selectedJobIds),
      selectedJobTypes: prevJobTypesMap?.get(pointId),
    }));
  }

  return tree.points
    .map((point) => {
      const selectedJobIds = pointJobMap.get(point.id);
      if (!selectedJobIds || selectedJobIds.size === 0) {
        return null;
      }
      if (point.jobs.length === 0 && point.needUnlock) {
        if (!selectedJobIds.has(LOCKED_CHAPTER_JOB_ID)) {
          return null;
        }
        return {
          pointId: point.id,
          selectedJobIds: [LOCKED_CHAPTER_JOB_ID],
          selectedJobTypes: prevJobTypesMap?.get(point.id),
        };
      }
      const matchedIds = point.jobs
        .map((job) => job.id)
        .filter((jobId) => selectedJobIds.has(jobId));
      if (matchedIds.length === 0) {
        return null;
      }
      return {
        pointId: point.id,
        selectedJobIds: matchedIds,
      };
    })
    .filter((point): point is NonNullable<typeof point> => point !== null);
}

function buildFlatJobs(tree: CourseSelectionTree | undefined): FlatCourseJob[] {
  if (!tree) {
    return [];
  }

  return tree.points.flatMap((point): FlatCourseJob[] => {
    if (point.jobs.length > 0) {
      return point.jobs.map((job) => ({
        ...job,
        pointId: point.id,
        pointTitle: point.title,
        hasFinished: point.hasFinished,
        needUnlock: point.needUnlock,
        isLockedChapter: false,
      }));
    }

    // 闯关锁定章节尚未开放，服务端不返回内部任务卡片；保留章节占位条目以便展示与勾选
    if (point.needUnlock) {
      return [
        {
          id: LOCKED_CHAPTER_JOB_ID,
          name: point.title,
          jobType: "video" as JobType,
          typeLabel: "待解锁章节",
          isCompleted: point.hasFinished,
          pointId: point.id,
          pointTitle: point.title,
          hasFinished: point.hasFinished,
          needUnlock: true,
          isLockedChapter: true,
        },
      ];
    }

    return [];
  });
}

// 模块级 in-flight Promise 表：避免对同一课程的重复 fetch_course_selection_tree 调用
// 第二次点击同卡片直接复用第一次的 Promise，不会再触发"加载失败"
const inflightTreeRequests = new Map<string, Promise<CourseSelectionTree | null>>();

export const useCourseStore = create<CourseState>((set, get) => ({
  courses: [],
  selectedCourseIds: [],
  activeCourseId: null,
  courseTypeFilter: "all",
  courseTrees: {},
  treeLoadingIds: [],
  learningSelections: {},
  isLoading: false,
  error: null,

  fetchCourses: async () => {
    set({ isLoading: true, error: null });
    try {
      const courses = await invoke<Course[]>("get_courses");
      set({ courses, isLoading: false });
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      set({ isLoading: false, error: message });
    }
  },

  fetchCourseTree: async (course) => {
    const { courseTrees } = get();
    if (courseTrees[course.id]) {
      return courseTrees[course.id];
    }
    // 复用 in-flight Promise，避免重复点击触发并发 fetch 且不返回 null
    const existing = inflightTreeRequests.get(course.id);
    if (existing) {
      return existing;
    }

    set((state) => ({
      treeLoadingIds: state.treeLoadingIds.includes(course.id)
        ? state.treeLoadingIds
        : [...state.treeLoadingIds, course.id],
      error: null,
    }));

    const request = (async (): Promise<CourseSelectionTree | null> => {
      try {
        const tree = await invoke<CourseSelectionTree>("get_course_selection_tree", {
          courseId: course.courseId,
          clazzId: course.clazzId,
          cpi: course.cpi,
        });
        set((state) => ({
          courseTrees: {
            ...state.courseTrees,
            [course.id]: tree,
          },
          treeLoadingIds: state.treeLoadingIds.filter((id) => id !== course.id),
        }));
        return tree;
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        set((state) => ({
          treeLoadingIds: state.treeLoadingIds.filter((id) => id !== course.id),
          error: message,
        }));
        return null;
      } finally {
        inflightTreeRequests.delete(course.id);
      }
    })();

    inflightTreeRequests.set(course.id, request);
    return request;
  },

  activateCourse: async (course) => {
    const state = get();
    let tree: CourseSelectionTree | null = state.courseTrees[course.id] ?? null;

    if (!tree) {
      tree = await state.fetchCourseTree(course);
    }

    set((currentState) => ({
      activeCourseId: course.id,
      selectedCourseIds: syncSelectedCourseIds(
        currentState.selectedCourseIds,
        course.id,
        currentState.learningSelections[course.id]?.selectedPoints.length ?? 0,
      ),
    }));
  },

  setActiveCourseId: (activeCourseId) => set({ activeCourseId }),

  setCourseTypeFilter: (courseTypeFilter) => set({ courseTypeFilter }),

  togglePointSelection: (course, pointId, checked) => {
    const state = get();
    const selection = ensureSelection(state, course);
    const point = state.courseTrees[course.id]?.points.find((item) => item.id === pointId);
    const selectedPoints = selection.selectedPoints.filter((item) => item.pointId !== pointId);

    if (checked && point) {
      if (point.jobs.length === 0 && point.needUnlock && !point.hasFinished) {
        selectedPoints.push({
          pointId,
          selectedJobIds: [LOCKED_CHAPTER_JOB_ID],
        });
      } else {
        selectedPoints.push({
          pointId,
          selectedJobIds: point.jobs
            .filter((job) => !job.isCompleted)
            .map((job) => job.id),
        });
      }
    }

    set(
      buildSelectionStateUpdate(state, course, {
        ...selection,
        selectedPoints,
      }),
    );
  },

  toggleJobSelection: (course, pointId, jobId, checked) => {
    const state = get();
    const selection = ensureSelection(state, course);
    const selectedPoints = [...selection.selectedPoints];
    const pointIndex = selectedPoints.findIndex((item) => item.pointId === pointId);

    if (pointIndex === -1) {
      if (!checked) {
        return;
      }
      selectedPoints.push({ pointId, selectedJobIds: [jobId] });
    } else {
      const target = selectedPoints[pointIndex];
      const selectedJobIds = checked
        ? Array.from(new Set([...target.selectedJobIds, jobId]))
        : target.selectedJobIds.filter((id) => id !== jobId);

      if (selectedJobIds.length === 0) {
        selectedPoints.splice(pointIndex, 1);
      } else {
        selectedPoints[pointIndex] = {
          ...target,
          selectedJobIds,
        };
      }
    }

    set(
      buildSelectionStateUpdate(state, course, {
        ...selection,
        selectedPoints,
      }),
    );
  },

  selectJobsByType: (course, types) => {
    const state = get();
    const tree = state.courseTrees[course.id];
    if (!tree) {
      return;
    }

    set(buildSelectionStateUpdate(state, course, buildSelectionFromTree(course, tree, types)));
  },

  selectAllJobsForCourse: (course) => {
    const state = get();
    const tree = state.courseTrees[course.id];
    if (!tree) {
      return;
    }

    set(buildSelectionStateUpdate(state, course, buildSelectionFromTree(course, tree)));
  },

  batchUpdateJobsForCourse: (course, jobs, mode) => {
    if (jobs.length === 0) {
      return;
    }

    const state = get();
    const selection = ensureSelection(state, course);
    const pointJobMap = new Map(
      selection.selectedPoints.map((point) => [point.pointId, new Set(point.selectedJobIds)]),
    );
    const prevJobTypesMap = new Map(
      selection.selectedPoints.map((point) => [point.pointId, point.selectedJobTypes]),
    );

    jobs.forEach((job) => {
      const currentSet = pointJobMap.get(job.pointId) ?? new Set<string>();

      if (mode === "select") {
        currentSet.add(job.id);
      } else if (mode === "clear") {
        currentSet.delete(job.id);
      } else if (currentSet.has(job.id)) {
        currentSet.delete(job.id);
      } else {
        currentSet.add(job.id);
      }

      if (currentSet.size === 0) {
        pointJobMap.delete(job.pointId);
      } else {
        pointJobMap.set(job.pointId, currentSet);
      }
    });

    set(
      buildSelectionStateUpdate(state, course, {
        ...selection,
        selectedPoints: buildSelectedPointsFromMap(
          state.courseTrees[course.id],
          pointJobMap,
          prevJobTypesMap,
        ),
      }),
    );
  },

  getFlatJobsForCourse: (courseId) => buildFlatJobs(get().courseTrees[courseId]),

  getSelectedLearningSelections: () => {
    const { selectedCourseIds, courses, learningSelections } = get();
    return selectedCourseIds
      .map((courseId): CourseLearningSelection | null => {
        const course = courses.find((item) => item.id === courseId);
        if (!course) {
          return null;
        }
        const selection = learningSelections[course.id];
        if (!selection || selection.selectedPoints.length === 0) {
          return null;
        }
        return {
          courseId: course.courseId,
          clazzId: course.clazzId,
          cpi: course.cpi,
          title: course.title,
          selectedPoints: selection.selectedPoints.map((point) => {
            const isLockedPlaceholder = point.selectedJobIds.includes(LOCKED_CHAPTER_JOB_ID);
            return {
              pointId: point.pointId,
              selectedJobIds: isLockedPlaceholder
                ? []
                : point.selectedJobIds,
              selectedJobTypes: point.selectedJobTypes ?? [],
            };
          }),
        };
      })
      .filter((item): item is CourseLearningSelection => item !== null);
  },

  markJobCompleted: (courseId, pointId, jobId) => {
    set((state) => {
      const matchedKeys = new Set<string>();
      for (const c of state.courses) {
        if (c.courseId === courseId || c.id === courseId) {
          matchedKeys.add(c.id);
        }
      }
      for (const [key, sel] of Object.entries(state.learningSelections)) {
        if (key === courseId || sel.courseId === courseId) {
          matchedKeys.add(key);
        }
      }
      if (state.courseTrees[courseId]) {
        matchedKeys.add(courseId);
      }
      if (matchedKeys.size === 0) {
        return {};
      }

      const nextTrees = { ...state.courseTrees };
      const nextSelections = { ...state.learningSelections };
      let nextSelectedCourseIds = state.selectedCourseIds;

      for (const key of matchedKeys) {
        const tree = nextTrees[key];
        if (tree) {
          nextTrees[key] = {
            ...tree,
            points: tree.points.map((point) => {
              if (point.id !== pointId) return point;
              const updatedJobs = point.jobs.map((job) =>
                job.id === jobId ? { ...job, isCompleted: true } : job,
              );
              const allDone =
                updatedJobs.length > 0 && updatedJobs.every((job) => job.isCompleted);
              return {
                ...point,
                hasFinished: point.hasFinished || (!point.needUnlock && allDone),
                jobs: updatedJobs,
              };
            }),
          };
        }

        const selection = nextSelections[key];
        if (selection) {
          const updatedPoints = selection.selectedPoints
            .map((point) => {
              if (point.pointId !== pointId) return point;
              return {
                ...point,
                selectedJobIds: point.selectedJobIds.filter((id) => id !== jobId),
              };
            })
            .filter((point) => point.selectedJobIds.length > 0);
          nextSelections[key] = {
            ...selection,
            selectedPoints: updatedPoints,
          };
          nextSelectedCourseIds = syncSelectedCourseIds(
            nextSelectedCourseIds,
            key,
            updatedPoints.length,
          );
        }
      }

      return {
        courseTrees: nextTrees,
        learningSelections: nextSelections,
        selectedCourseIds: nextSelectedCourseIds,
      };
    });
  },

  invalidateCourseTree: (courseId) => {
    set((state) => {
      const nextTrees = { ...state.courseTrees };
      let changed = false;
      for (const c of state.courses) {
        if ((c.courseId === courseId || c.id === courseId) && nextTrees[c.id]) {
          delete nextTrees[c.id];
          changed = true;
        }
      }
      if (nextTrees[courseId]) {
        delete nextTrees[courseId];
        changed = true;
      }
      return changed ? { courseTrees: nextTrees } : {};
    });
  },

  reset: () =>
    set({
      courses: [],
      selectedCourseIds: [],
      activeCourseId: null,
      courseTypeFilter: "all",
      courseTrees: {},
      treeLoadingIds: [],
      learningSelections: {},
      isLoading: false,
      error: null,
    }),
}));
