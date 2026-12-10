# -*- coding: utf-8 -*-
import json
import time

from api.base import SessionManager
from api.config import GlobalConst as gc
from api.logger import logger


class Live:
    def __init__(self, attachment: dict, defaults: dict, course_id: str):
        self.attachment = attachment
        self.defaults = defaults  # 包含用户ID、课程ID等信息
        self.course_id = course_id  # 课程ID
        self.name = self.attachment.get("property", {}).get("title", "未知直播")  # 直播名称
        self.headers = gc.HEADERS.copy()
        self.headers.update({
            "Referer": "https://mooc1.chaoxing.com/ananas/modules/live/index.html?v=2022-1214-1139"
        })

    def set_course_relation(self) -> bool:
        """绑定直播与课程任务点关系（对齐官网 modules/live/index.html setLiveANDCourseRelation）"""
        job_id = str(self.attachment.get("property", {}).get("_jobid") or self.attachment.get("jobid") or "")
        knowledge_id = str(self.defaults.get("knowledgeid") or "")
        aid = str(self.attachment.get("aid") or "")
        if not all([job_id, knowledge_id, self.course_id]):
            return False

        url = (
            f"https://mooc1.chaoxing.com/mooc-ans/live/relation?"
            f"courseid={self.course_id}&knowledgeid={knowledge_id}&ut=s&jobid={job_id}&aid={aid}"
        )
        session = SessionManager.get_session()
        try:
            response = session.get(url, headers=self.headers, timeout=10)
            response.raise_for_status()
            logger.debug(f"直播课程关联响应: {response.text}")
            return True
        except Exception as e:
            logger.warning(f"直播课程关联失败: {str(e)}")
            return False

    def do_finish(self, is_start: bool = False):
        """提交直播观看时长（核心方法）"""
        # 从直播信息中提取关键参数（兼容数字型 JSON 字段）
        prop = self.attachment.get("property", {})
        stream_name = str(prop.get("streamName") or "")
        vdoid = str(prop.get("vdoid") or "")
        user_id = str(self.defaults.get("userid") or "")

        if not all([stream_name, vdoid, user_id]):
            logger.error("缺少直播必要参数，无法提交时长")
            return False

        is_start_flag = 1 if is_start else 0
        # 构造时长记录请求URL（超星直播时长记录接口）
        url = f"https://zhibo.chaoxing.com/saveTimePc?streamName={stream_name}&vdoid={vdoid}&userId={user_id}&isStart={is_start_flag}&t={int(time.time() * 1000)}&courseId={self.course_id}"

        # 发送请求记录时长
        session = SessionManager.get_session()
        try:
            response = session.get(url, headers=self.headers, timeout=10)
            response.raise_for_status()
            logger.debug(f"直播时长提交响应: {response.text}")
            return response.text.strip() == "@success"  # 响应为@success表示提交成功
        except Exception as e:
            logger.error(f"提交直播时长失败: {str(e)}")
            return False

    def get_status(self) -> dict | None:
        """获取直播状态（总时长等信息）"""
        prop = self.attachment.get("property", {})
        live_id = str(prop.get("liveId") or "")
        user_id = str(self.defaults.get("userid") or "")
        clazz_id = str(self.defaults.get("clazzId") or "")
        knowledge_id = str(self.defaults.get("knowledgeid") or "")
        job_id = str(prop.get("_jobid") or self.attachment.get("jobid") or "")

        if not all([live_id, user_id, clazz_id, knowledge_id]):
            logger.error("缺少直播状态查询必要参数")
            return None

        # 构造直播状态请求URL
        status_url = f"https://mooc1.chaoxing.com/ananas/live/liveinfo?liveid={live_id}&userid={user_id}&clazzid={clazz_id}&knowledgeid={knowledge_id}&courseid={self.course_id}&jobid={job_id}&ut=s"

        # 发送请求并解析状态（包含总时长）
        session = SessionManager.get_session()
        try:
            response = session.get(status_url, headers=self.headers, timeout=10)
            response.raise_for_status()
            return json.loads(response.text)  # 返回包含总时长的状态字典
        except Exception as e:
            logger.error(f"获取直播状态失败: {str(e)}")
            return None
