# -*- coding: utf-8 -*-
"""Issue #612 的回归测试：未开放章节不再无限重试."""
import os
import sys
import threading
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import main  # noqa: E402


class DummyChaoxing:
    """仅提供 process_chapter 所需的最小接口，不发任何网络请求."""

    def __init__(self, job_info):
        """初始化测试替身，保存固定的任务点数据."""
        self.job_info = job_info
        self.rate_limiter = _NoopRateLimiter()

    def get_job_list(self, course, point):
        return self.job_info["jobs"], self.job_info["job_info"]


class _NoopRateLimiter:
    def limit_rate(self, *args, **kwargs):
        return None


class JobProcessorTestCase(unittest.TestCase):
    def setUp(self):
        main.logger.remove()  # 关闭所有 handler，避免测试日志刷屏

    def _make_processor(self, job_info, notopen_action="retry", max_tries=3):
        course = {"title": "课程"}
        point = {"title": "章节", "has_finished": False}
        task = main.ChapterTask(index=0, point=point, course=course)
        config = {
            "speed": 1.0,
            "jobs": 1,
            "notopen_action": notopen_action,
            "retry_interval": 0.01,
        }
        processor = main.JobProcessor(DummyChaoxing(job_info), [task], config)
        processor.max_tries = max_tries
        return processor, task

    def _run_with_timeout(self, processor, timeout=5.0):
        """在独立线程中运行 run()，超时抛出异常，避免旧代码无限重试导致测试永久卡死."""
        exception = {}

        def target():
            try:
                processor.run()
            except BaseException as exc:  # noqa: BLE001 - 子线程异常需在主线程重新抛出
                exception["exc"] = exc

        thread = threading.Thread(target=target)
        thread.daemon = True
        thread.start()
        thread.join(timeout)
        if thread.is_alive():
            self.fail(
                f"JobProcessor.run() 超过 {timeout}s 未返回，疑似无限重试（Issue #612）"
            )
        if exception:
            raise exception["exc"]

    def _not_open_job_info(self):
        return {"jobs": [], "job_info": {"notOpen": True}}

    def _error_job_info(self):
        # 未知任务类型会走 ERROR 分支，不依赖网络。
        return {"jobs": [{"type": "unknown"}], "job_info": {}}

    def test_not_open_does_not_retry_forever(self):
        processor, _ = self._make_processor(self._not_open_job_info(), max_tries=3)
        self._run_with_timeout(processor)

    def test_not_open_tries_increment(self):
        processor, task = self._make_processor(self._not_open_job_info(), max_tries=3)
        self._run_with_timeout(processor)
        self.assertEqual(task.tries, 3)

    def test_not_open_stops_after_max_tries(self):
        processor, task = self._make_processor(self._not_open_job_info(), max_tries=3)
        self._run_with_timeout(processor)
        self.assertEqual(task.tries, 3)
        self.assertTrue(processor.task_queue.empty())
        self.assertTrue(processor.retry_queue.empty())
        self.assertEqual(processor.task_queue.unfinished_tasks, 0)

    def test_not_open_queue_joins_normally(self):
        for _ in range(3):
            processor, _ = self._make_processor(self._not_open_job_info(), max_tries=3)
            self._run_with_timeout(processor)

    def test_not_open_continue_skips_without_retry(self):
        processor, task = self._make_processor(
            self._not_open_job_info(), notopen_action="continue", max_tries=3
        )
        self._run_with_timeout(processor)
        self.assertEqual(task.tries, 0)
        self.assertTrue(processor.retry_queue.empty())

    def test_error_retry_behavior_unchanged(self):
        processor, task = self._make_processor(self._error_job_info(), max_tries=3)
        self._run_with_timeout(processor)
        self.assertEqual(task.tries, 3)
        self.assertIn(task, processor.failed_tasks)

    def test_success_does_not_retry(self):
        # 已完成章节直接 SUCCESS，不应有任何重试。
        # 用"任务列表为空、非未开放"的替身，模拟所有任务 isPassed 的场景。
        course = {"title": "课程"}
        point = {"title": "章节", "has_finished": True}
        task = main.ChapterTask(index=0, point=point, course=course)
        config = {
            "speed": 1.0,
            "jobs": 1,
            "notopen_action": "retry",
            "retry_interval": 0.01,
        }
        finished_job_info = {"jobs": [], "job_info": {}}
        processor = main.JobProcessor(DummyChaoxing(finished_job_info), [task], config)
        processor.max_tries = 3
        self._run_with_timeout(processor)
        self.assertEqual(task.tries, 0)
        self.assertTrue(processor.retry_queue.empty())

    def test_has_finished_skips_without_fetching_jobs(self):
        """平台已明确标记 has_finished=True 的章节应直接跳过，不再重复调用 get_job_list."""
        class CountingChaoxing(DummyChaoxing):
            def __init__(self, job_info):
                super().__init__(job_info)
                self.calls = 0

            def get_job_list(self, course, point):
                self.calls += 1
                return super().get_job_list(course, point)

        course = {"title": "课程"}
        point = {"title": "已完成章节", "has_finished": True}
        task = main.ChapterTask(index=0, point=point, course=course)
        config = {
            "speed": 1.0,
            "jobs": 1,
            "notopen_action": "retry",
            "retry_interval": 0.01,
        }
        cx = CountingChaoxing(self._error_job_info())
        processor = main.JobProcessor(cx, [task], config)
        processor.max_tries = 1
        self._run_with_timeout(processor)
        self.assertEqual(cx.calls, 0)
        self.assertEqual(task.tries, 0)
        self.assertEqual(task.result, main.ChapterResult.SUCCESS)

    def test_locked_course_runs_chapters_strictly_sequentially(self):
        """存在锁定章节时，前置章节（含重试）未完成前绝不提前执行后续锁定章节."""
        events = []

        class SequentialLockChaoxing:
            def __init__(self):
                self.rate_limiter = _NoopRateLimiter()
                self.ch0_attempts = 0
                self.ch0_done = False

            def get_job_list(self, course, point):
                pid = point["id"]
                events.append(pid)
                if pid == "ch0":
                    self.ch0_attempts += 1
                    if self.ch0_attempts == 1:
                        # 首次失败触发重试，验证重试期间不会跳到 ch1
                        return [{"type": "unknown"}], {}
                    self.ch0_done = True
                    return [], {}
                if not self.ch0_done:
                    return [], {"notOpen": True}
                return [], {}

        course = {"title": "锁定课程"}
        tasks = [
            main.ChapterTask(index=0, point={"id": "ch0", "title": "第一章", "has_finished": False, "need_unlock": False}, course=course),
            main.ChapterTask(index=1, point={"id": "ch1", "title": "第二章", "has_finished": False, "need_unlock": True}, course=course),
        ]
        config = {
            "speed": 1.0,
            "jobs": 4,
            "notopen_action": "retry",
            "retry_interval": 0.01,
        }
        cx = SequentialLockChaoxing()
        processor = main.JobProcessor(cx, tasks, config, sequential=True)
        processor.max_tries = 3
        self._run_with_timeout(processor)
        self.assertEqual(events, ["ch0", "ch0", "ch1"])
        self.assertEqual(tasks[1].tries, 0)
        self.assertEqual(tasks[1].result, main.ChapterResult.SUCCESS)

    def test_is_course_locked_detection(self):
        """hasLocked 或任意章节 need_unlock 均应判定为锁定课程."""
        self.assertTrue(main.is_course_locked({"hasLocked": True, "points": []}))
        self.assertTrue(main.is_course_locked({"hasLocked": False, "points": [{"need_unlock": True}]}))
        self.assertFalse(main.is_course_locked({"hasLocked": False, "points": [{"need_unlock": False}]}))


if __name__ == "__main__":
    unittest.main()