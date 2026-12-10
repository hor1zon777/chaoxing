import time

from api.live import Live
from api.logger import logger


class LiveProcessor:
    @staticmethod
    def run_live(live: Live, speed: float = 1.0):
        """循环提交直播时长，直到达到总时长"""
        # 先建立直播与课程任务点关联
        live.set_course_relation()

        # 获取直播状态（包含总时长）
        live_status = live.get_status()
        if not live_status:
            logger.error("直播状态获取失败，无法继续")
            return False

        # 解析直播总时长（单位：秒）
        try:
            duration = live_status.get("temp", {}).get("data", {}).get("duration", 0)
            if not duration:
                logger.warning("无法获取直播总时长，默认按30分钟处理")
                duration = 30 * 60  # 默认30分钟
        except Exception as e:
            logger.error(f"解析直播时长失败: {str(e)}")
            return False

        # 根据播放速度调整所需时间
        adjusted_duration = duration / speed
        total_minutes = max(1, (int(adjusted_duration) + 59) // 60)  # 转换为分钟（向上取整）
        logger.info(f"开始刷取直播'{live.name}'，总时长{total_minutes}分钟（已根据倍速调整）")

        success_count = 0
        # 循环提交时长（每59秒一次，模拟持续观看）
        for i in range(total_minutes):
            logger.info(f"直播'{live.name}'已观看{i + 1}/{total_minutes}分钟")
            is_start = (i == 0)
            success = live.do_finish(is_start=is_start)  # 提交当前时长
            if not success:
                logger.warning(f"第{i + 1}分钟时长提交失败，将重试")
                # 失败重试一次
                time.sleep(5)
                success = live.do_finish(is_start=is_start)
            if success:
                success_count += 1

            # 根据倍速调整间隔时间
            if i + 1 < total_minutes:
                sleep_time = 59 / speed
                time.sleep(sleep_time)

        if success_count == 0:
            logger.error(f"直播'{live.name}'全部时长提交失败")
            return False

        logger.success(f"直播'{live.name}'时长刷取完成（成功 {success_count}/{total_minutes} 次）")
        return True
