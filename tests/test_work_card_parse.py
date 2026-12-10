# -*- coding: utf-8 -*-
"""作业与任务卡片完成判定回归测试（对齐超星官网 greenligth 规则）."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from api.decode import _process_attachment_cards, _process_work_task  # noqa: E402


# 官网未完成作业卡片：job=True 且存在顶层 jobid
PENDING_WORK_CARD = {
    "begins": 0,
    "otherInfo": "nodeId_1252611274-cpi_509356535",
    "ends": 0,
    "job": True,
    "jobid": "work-e0d4423ac0d74749bad4d6344d020bec",
    "property": {
        "module": "work",
        "worktype": "workA",
        "mid": "6534134301911533884027574",
        "title": "结构的完整",
        "workid": "e0d4423ac0d74749bad4d6344d020bec",
        "_jobid": "work-e0d4423ac0d74749bad4d6344d020bec",
    },
    "mid": "6534134301911533884027574",
    "enc": "7fb117291cf60a00adc176a214b21597",
    "type": "workid",
    "aid": "2073846339",
}

# 官网已完成作业卡片：job 被移除且无 isPassed，保留顶层 jobid（m.jobid && !m.job => 绿灯）
COMPLETED_WORK_CARD = {
    "begins": 0,
    "otherInfo": "nodeId_1252611211-cpi_509356535",
    "ends": 0,
    "jobid": "work-d4492116d4ff4802b0feec91dacfc6ef",
    "property": {
        "module": "work",
        "worktype": "workA",
        "mid": "8719932561131533882603993",
        "title": "手法的突破",
        "workid": "d4492116d4ff4802b0feec91dacfc6ef",
        "_jobid": "work-d4492116d4ff4802b0feec91dacfc6ef",
    },
    "mid": "8719932561131533882603993",
    "enc": "7fb117291cf60a00adc176a214b21597",
    "type": "workid",
    "aid": "2073846339",
}

# 官网非任务点练习卡片：既无 job 又无顶层 jobid
NON_TASK_WORK_CARD = {
    "begins": 0,
    "otherInfo": "nodeId_1041511324-cpi_427736946",
    "ends": 0,
    "property": {
        "module": "work",
        "worktype": "workA",
        "mid": "180350769341757573903942",
        "title": "练习1",
        "workid": "5046cd0550394be09cd7d6fa60683c35",
        "_jobid": "work-5046cd0550394be09cd7d6fa60683c35",
    },
    "mid": "180350769341757573903942",
    "enc": "7fb117291cf60a00adc176a214b21597",
    "type": "workid",
    "aid": "2073846339",
}


class WorkCardParseTest(unittest.TestCase):
    def test_pending_work_card_kept(self):
        """job=True 的待完成作业卡片应被解析返回."""
        jobs = _process_attachment_cards([dict(PENDING_WORK_CARD)])
        self.assertEqual(len(jobs), 1)
        self.assertEqual(jobs[0]["type"], "workid")
        self.assertEqual(jobs[0]["jobid"], "work-e0d4423ac0d74749bad4d6344d020bec")

    def test_completed_work_card_without_is_passed_skipped(self):
        """有顶层 jobid 但无 job 字段的已完成作业应按官网绿灯规则跳过."""
        jobs = _process_attachment_cards([dict(COMPLETED_WORK_CARD)])
        self.assertEqual(len(jobs), 0)

    def test_non_task_card_without_job_and_jobid_skipped(self):
        """既无 job 又无顶层 jobid 的非任务点附件应跳过."""
        jobs = _process_attachment_cards([dict(NON_TASK_WORK_CARD)])
        self.assertEqual(len(jobs), 0)

    def test_jobid_extracted_from_property(self):
        """_process_work_task 在无顶层 jobid 时仍可回退读取 property._jobid."""
        job = _process_work_task(dict(NON_TASK_WORK_CARD))
        self.assertEqual(job["jobid"], "work-5046cd0550394be09cd7d6fa60683c35")
        self.assertEqual(job["mid"], "180350769341757573903942")
        self.assertEqual(job["enc"], "7fb117291cf60a00adc176a214b21597")

    def test_passed_card_still_skipped(self):
        """已通过的作业卡片应被跳过."""
        card = dict(PENDING_WORK_CARD)
        card["isPassed"] = True
        jobs = _process_attachment_cards([card])
        self.assertEqual(len(jobs), 0)

    def test_read_card_without_job_still_works(self):
        """阅读卡片按 property.read 判断完成与否."""
        read_card = {
            "type": "read",
            "property": {"read": False, "title": "阅读材料", "id": "123"},
            "jobid": "read-123",
        }
        jobs = _process_attachment_cards([read_card])
        self.assertEqual(len(jobs), 1)
        self.assertEqual(jobs[0]["type"], "read")

        done_read = {
            "type": "read",
            "property": {"read": True, "title": "已读材料", "id": "124"},
            "jobid": "read-124",
        }
        self.assertEqual(len(_process_attachment_cards([done_read])), 0)


if __name__ == "__main__":
    unittest.main()
