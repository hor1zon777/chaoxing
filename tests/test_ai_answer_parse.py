# -*- coding: utf-8 -*-
"""AI 大模型题库解析响应的回归测试: content 为空、答案只在 reasoning_content 时也要能作答."""
import json
import os
import sys
import unittest
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from api.answer import AI, SiliconFlow, message_answer_text, _parse_batch_ai_response  # noqa: E402

ANSWER_JSON = json.dumps({"Answer": ["光合作用"]}, ensure_ascii=False)


class MessageAnswerTextTest(unittest.TestCase):
    def test_prefers_content(self):
        msg = SimpleNamespace(content=ANSWER_JSON, reasoning_content='思考过程')
        self.assertEqual(message_answer_text(msg), ANSWER_JSON)

    def test_falls_back_to_reasoning_content(self):
        msg = SimpleNamespace(content=None, reasoning_content=ANSWER_JSON)
        self.assertEqual(message_answer_text(msg), ANSWER_JSON)

    def test_blank_content_falls_back(self):
        msg = SimpleNamespace(content='   \n', reasoning_content=ANSWER_JSON)
        self.assertEqual(message_answer_text(msg), ANSWER_JSON)

    def test_missing_attributes(self):
        self.assertEqual(message_answer_text(SimpleNamespace()), '')


def _make_ai(retry_times='0', extra_conf=None):
    ai = AI()
    conf = {
        'endpoint': 'http://127.0.0.1:9/v1',
        'key': 'test-key',
        'model': 'test-model',
        'http_proxy': '',
        'min_interval_seconds': '0',
        'ai_retry_times': str(retry_times),
    }
    if extra_conf:
        conf.update(extra_conf)
    ai.config_set(conf)
    ai._init_tiku()
    return ai


def _make_siliconflow(retry_times='0', extra_conf=None):
    sf = SiliconFlow()
    conf = {
        'siliconflow_endpoint': 'http://127.0.0.1:9/v1/chat/completions',
        'siliconflow_key': 'test-key',
        'siliconflow_model': 'test-model',
        'min_interval_seconds': '0',
        'ai_retry_times': str(retry_times),
    }
    if extra_conf:
        conf.update(extra_conf)
    sf.config_set(conf)
    sf._init_tiku()
    return sf


class AIQueryTest(unittest.TestCase):
    Q_INFO = {'type': 'single', 'title': '植物吸收光能转化为什么?', 'options': 'A. 光合作用\nB. 呼吸作用'}

    def _run(self, message):
        client = mock.MagicMock()
        client.chat.completions.create.return_value = SimpleNamespace(
            choices=[SimpleNamespace(message=message)]
        )
        with mock.patch('api.answer.OpenAI', return_value=client):
            return _make_ai()._query(self.Q_INFO)

    def test_reasoning_only_response_is_parsed(self):
        """思考模式正文为空时, 旧代码只会报「无法解析大模型输出内容」并返回 None."""
        msg = SimpleNamespace(content=None, reasoning_content=ANSWER_JSON)
        self.assertEqual(self._run(msg), '光合作用')

    def test_normal_response_still_parsed(self):
        msg = SimpleNamespace(content=ANSWER_JSON, reasoning_content=None)
        self.assertEqual(self._run(msg), '光合作用')

    def test_markdown_wrapped_response(self):
        msg = SimpleNamespace(content='```json\n' + ANSWER_JSON + '\n```', reasoning_content=None)
        self.assertEqual(self._run(msg), '光合作用')

    def test_unparsable_response_returns_none(self):
        msg = SimpleNamespace(content='抱歉，我无法回答', reasoning_content=None)
        self.assertIsNone(self._run(msg))

    def test_unparsable_response_is_not_logged(self):
        """模型输出可能带有题干与个人信息, 解析失败只记异常类型和长度."""
        msg = SimpleNamespace(content='抱歉，无法作答，题干含考生张三', reasoning_content=None)
        with mock.patch('api.answer.logger') as fake_logger:
            self.assertIsNone(self._run(msg))
        logged = ' '.join(
            str(arg) for call in fake_logger.error.call_args_list for arg in call.args
        )
        self.assertIn('JSONDecodeError', logged)
        self.assertIn('长度', logged)
        self.assertNotIn('张三', logged)

    def test_retry_succeeds_after_failures(self):
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            RuntimeError('timeout'),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content='无效', reasoning_content=None))]),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content=ANSWER_JSON, reasoning_content=None))]),
        ]
        with mock.patch('api.answer.OpenAI', return_value=client):
            result = _make_ai(retry_times=2)._query(self.Q_INFO)
        self.assertEqual(result, '光合作用')
        self.assertEqual(client.chat.completions.create.call_count, 3)

    def test_retry_exhausted_returns_none(self):
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            RuntimeError('502'),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content='', reasoning_content=None))]),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content='{"Answer": []}', reasoning_content=None))]),
        ]
        with mock.patch('api.answer.OpenAI', return_value=client):
            result = _make_ai(retry_times=2)._query(self.Q_INFO)
        self.assertIsNone(result)
        self.assertEqual(client.chat.completions.create.call_count, 3)

    def test_retry_zero_only_attempts_once(self):
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            RuntimeError('502'),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content=ANSWER_JSON, reasoning_content=None))]),
        ]
        with mock.patch('api.answer.OpenAI', return_value=client):
            result = _make_ai(retry_times=0)._query(self.Q_INFO)
        self.assertIsNone(result)
        self.assertEqual(client.chat.completions.create.call_count, 1)


class StudyWorkAiSkipTest(unittest.TestCase):
    def test_finishes_current_work_and_skips_subsequent_works(self):
        from api.base import Chaoxing, StudyResult

        ai = _make_ai(retry_times=1)
        ai.SUBMIT = True
        ai.COVER_RATE = 0.0
        ai.query_all = mock.MagicMock(return_value=[None, '呼吸作用'])

        cx = Chaoxing(account=None, tiku=ai, query_delay=0)

        fake_session = mock.MagicMock()
        fake_get_resp = SimpleNamespace(status_code=200, text='<html>work</html>')
        fake_post_resp = SimpleNamespace(status_code=200, json=lambda: {'status': True, 'msg': 'ok'})
        fake_session.get.return_value = fake_get_resp
        fake_session.post.return_value = fake_post_resp

        sample_questions = {
            'questions': [
                {
                    'id': '1',
                    'title': '第一题',
                    'type': 'single',
                    'options': 'A 光合作用\nB 呼吸作用',
                    'answerField': {'answertype1': '0'},
                },
                {
                    'id': '2',
                    'title': '第二题',
                    'type': 'single',
                    'options': 'A 光合作用\nB 呼吸作用',
                    'answerField': {'answertype2': '0'},
                },
            ]
        }

        course = {'courseId': 'c1', 'clazzId': 'cl1'}
        job1 = {'jobid': 'work-1', 'enc': 'e1', 'name': '作业1'}
        job2 = {'jobid': 'work-2', 'enc': 'e2', 'name': '作业2'}
        job_info = {'knowledgeid': 'k1', 'ktoken': 'kt', 'cpi': 'cpi'}

        with mock.patch('api.base.SessionManager.get_session', return_value=fake_session), \
             mock.patch('api.base.decode_questions_info', return_value=sample_questions):
            res1 = cx.study_work(course, job1, job_info)
            res2 = cx.study_work(course, job2, job_info)

        self.assertEqual(res1, StudyResult.SUCCESS)
        self.assertEqual(res2, StudyResult.SUCCESS)
        self.assertTrue(ai.should_skip_subsequent_works())
        # 第一份作业拉取题目、查询 AI 并提交一次；第二份作业直接跳过，不再请求也不再查询 AI
        self.assertEqual(fake_session.get.call_count, 1)
        self.assertEqual(fake_session.post.call_count, 1)
        self.assertEqual(ai.query_all.call_count, 1)
        posted = fake_session.post.call_args.kwargs['data']
        self.assertIn(posted['answer1'], ('A', 'B'))
        self.assertEqual(posted['answer2'], 'B')


class AIBatchQueryTest(unittest.TestCase):
    QUESTIONS = [
        {'type': 'single', 'title': '植物吸收光能转化为什么?', 'options': 'A 光合作用\nB 呼吸作用'},
        {'type': 'multiple', 'title': '以下属于水果的是?', 'options': 'A 苹果\nB 香蕉\nC 石头'},
        {'type': 'judgement', 'title': '地球是圆的。', 'options': ''},
        {'type': 'completion', 'title': '水的化学式是___。', 'options': ''},
        {'type': 'shortanswer', 'title': '请简述光合作用的意义。', 'options': ''},
    ]

    def test_whole_work_merges_all_types_and_large_count_into_single_call(self):
        """整道大题（含单选/多选/判断/填空/简答/其他、超过 5 题及超长题干）合并为 1 次 API 调用，不拆小题."""
        long_title = '超长背景材料：' + ('测试内容' * 2000)
        questions = [
            {'type': 'single', 'title': long_title, 'options': 'A 光合作用\nB 呼吸作用'},
            self.QUESTIONS[1],
            self.QUESTIONS[2],
            self.QUESTIONS[3],
            self.QUESTIONS[4],
            {'type': 'single', 'title': '第6题', 'options': 'A 选项1\nB 选项2'},
            {'type': 'unknown', 'title': '第7题其他类型', 'options': ''},
        ]
        batch_reply = json.dumps({
            'Answers': [
                {'id': 1, 'Answer': ['光合作用']},
                {'id': 2, 'Answer': ['苹果', '香蕉']},
                {'id': 3, 'Answer': ['正确']},
                {'id': 4, 'Answer': ['H2O']},
                {'id': 5, 'Answer': ['合成有机物并释放氧气']},
                {'id': 6, 'Answer': ['选项2']},
                {'id': 7, 'Answer': ['其他答案']},
            ]
        }, ensure_ascii=False)
        client = mock.MagicMock()
        client.chat.completions.create.return_value = SimpleNamespace(
            choices=[SimpleNamespace(message=SimpleNamespace(content=batch_reply, reasoning_content=None))]
        )
        ai = _make_ai(retry_times=2)
        with mock.patch('api.answer.OpenAI', return_value=client):
            answers = ai._query_all(questions)

        self.assertEqual(
            answers,
            ['光合作用', '苹果\n香蕉', '正确', 'H2O', '合成有机物并释放氧气', '选项2', '其他答案'],
        )
        self.assertEqual(client.chat.completions.create.call_count, 1)
        sent_messages = client.chat.completions.create.call_args.kwargs['messages']
        self.assertIn('简答题', sent_messages[0]['content'])
        self.assertIn('【第7题】', sent_messages[-1]['content'])

    def test_legacy_ai_batch_size_config_still_asks_whole_work_in_single_call(self):
        """旧配置中残留 ai_batch_size=1 也不会拆分为逐题提问."""
        batch_reply = json.dumps({
            'Answers': [
                {'id': 1, 'Answer': ['光合作用']},
                {'id': 2, 'Answer': ['正确']},
                {'id': 3, 'Answer': ['简答内容']},
            ]
        }, ensure_ascii=False)
        client = mock.MagicMock()
        client.chat.completions.create.return_value = SimpleNamespace(
            choices=[SimpleNamespace(message=SimpleNamespace(content=batch_reply, reasoning_content=None))]
        )
        ai = _make_ai(retry_times=1, extra_conf={'ai_batch_size': '1'})
        with mock.patch('api.answer.OpenAI', return_value=client):
            answers = ai._query_all([self.QUESTIONS[0], self.QUESTIONS[2], self.QUESTIONS[4]])

        self.assertEqual(answers, ['光合作用', '正确', '简答内容'])
        self.assertEqual(client.chat.completions.create.call_count, 1)

    def test_partial_missing_answer_retries_remaining_in_single_call(self):
        """整题响应漏答多题时，保留已成功题目，剩余未命中题目合并为 1 次重试，不逐题拆分."""
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            # 首次整题提问：命中第 1、2 题，漏掉第 3、4 题
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(
                content=json.dumps({'Answers': [
                    {'id': 1, 'Answer': ['光合作用']},
                    {'id': 2, 'Answer': ['苹果', '香蕉']},
                ]}, ensure_ascii=False),
                reasoning_content=None,
            ))]),
            # 第二次：剩余 2 题一起重试
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(
                content=json.dumps({'Answers': [
                    {'id': 1, 'Answer': ['正确']},
                    {'id': 2, 'Answer': ['合成有机物并释放氧气']},
                ]}, ensure_ascii=False),
                reasoning_content=None,
            ))]),
        ]
        ai = _make_ai(retry_times=2)
        with mock.patch('api.answer.OpenAI', return_value=client):
            answers = ai._query_all([self.QUESTIONS[0], self.QUESTIONS[1], self.QUESTIONS[2], self.QUESTIONS[4]])

        self.assertEqual(answers, ['光合作用', '苹果\n香蕉', '正确', '合成有机物并释放氧气'])
        self.assertEqual(client.chat.completions.create.call_count, 2)

    def test_unparsable_batch_response_retries_whole_without_splitting_or_logging_raw(self):
        """模型输出非 JSON 时整题重试而非拆成逐题查询，且日志不打印原文."""
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(
                content='抱歉，考生李四的题目无法按批量JSON返回',
                reasoning_content=None,
            ))]),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(
                content=json.dumps({'Answers': [
                    {'id': 1, 'Answer': ['光合作用']},
                    {'id': 2, 'Answer': ['正确']},
                    {'id': 3, 'Answer': ['简答内容']},
                ]}, ensure_ascii=False),
                reasoning_content=None,
            ))]),
        ]
        ai = _make_ai(retry_times=2)
        with mock.patch('api.answer.OpenAI', return_value=client), \
             mock.patch('api.answer.logger') as fake_logger:
            answers = ai._query_all([self.QUESTIONS[0], self.QUESTIONS[2], self.QUESTIONS[4]])

        self.assertEqual(answers, ['光合作用', '正确', '简答内容'])
        self.assertEqual(client.chat.completions.create.call_count, 2)
        logged = ' '.join(
            str(arg) for call in fake_logger.error.call_args_list for arg in call.args
        )
        self.assertNotIn('李四', logged)

    def test_zero_matched_answers_retries_whole_without_splitting(self):
        """返回空 Answers 时整题重试，不降级逐题提问."""
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(
                content='{"Answers": []}',
                reasoning_content=None,
            ))]),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(
                content=json.dumps({'Answers': [
                    {'id': 1, 'Answer': ['光合作用']},
                    {'id': 2, 'Answer': ['正确']},
                ]}, ensure_ascii=False),
                reasoning_content=None,
            ))]),
        ]
        ai = _make_ai(retry_times=2)
        with mock.patch('api.answer.OpenAI', return_value=client):
            answers = ai._query_all([self.QUESTIONS[0], self.QUESTIONS[2]])

        self.assertEqual(answers, ['光合作用', '正确'])
        self.assertEqual(client.chat.completions.create.call_count, 2)

    def test_single_question_work_accepts_single_answer_format(self):
        """整份作业只有 1 题时兼容单题 {"Answer": [...]} 输出格式."""
        client = mock.MagicMock()
        client.chat.completions.create.return_value = SimpleNamespace(
            choices=[SimpleNamespace(message=SimpleNamespace(
                content=json.dumps({'Answer': ['光合作用']}, ensure_ascii=False),
                reasoning_content=None,
            ))]
        )
        ai = _make_ai(retry_times=1)
        with mock.patch('api.answer.OpenAI', return_value=client):
            answers = ai._query_all([self.QUESTIONS[0]])

        self.assertEqual(answers, ['光合作用'])
        self.assertEqual(client.chat.completions.create.call_count, 1)

    def test_batch_retry_zero_does_not_retry(self):
        client = mock.MagicMock()
        client.chat.completions.create.return_value = SimpleNamespace(
            choices=[SimpleNamespace(message=SimpleNamespace(content='无效输出', reasoning_content=None))]
        )
        ai = _make_ai(retry_times=0)
        with mock.patch('api.answer.OpenAI', return_value=client):
            answers = ai._query_all([self.QUESTIONS[0], self.QUESTIONS[2]])

        self.assertEqual(answers, [None, None])
        self.assertEqual(client.chat.completions.create.call_count, 1)

    def test_parse_batch_response_variants(self):
        # Markdown + 前后说明文字 + 布尔值/字符串 id
        raw = '答案如下：\n```json\n{"answers": [{"id": "第1题", "answer": "选项A"}, {"id": "2", "answer": [true]}]}\n```'
        self.assertEqual(_parse_batch_ai_response(raw, 2), {1: '选项A', 2: '正确'})
        # 顶层映射格式
        self.assertEqual(_parse_batch_ai_response('{"1": ["选项A"], "2": "错误"}', 2), {1: '选项A', 2: '错误'})
        # 单题简写格式
        self.assertEqual(_parse_batch_ai_response('{"Answer": ["光合作用"]}', 1), {1: '光合作用'})
        self.assertEqual(_parse_batch_ai_response('{"Answers": ["苹果", "香蕉"]}', 1), {1: '苹果\n香蕉'})

    def test_siliconflow_whole_work_merges_all_types(self):
        batch_reply = json.dumps({
            'Answers': [
                {'id': 1, 'Answer': ['光合作用']},
                {'id': 2, 'Answer': ['正确']},
                {'id': 3, 'Answer': ['合成有机物并释放氧气']},
            ]
        }, ensure_ascii=False)
        fake_resp = SimpleNamespace(
            status_code=200,
            text='',
            json=lambda: {'choices': [{'message': {'content': batch_reply}}]},
        )
        sf = _make_siliconflow(retry_times=1)
        with mock.patch('api.answer.requests.post', return_value=fake_resp) as post_mock:
            answers = sf._query_all([self.QUESTIONS[0], self.QUESTIONS[2], self.QUESTIONS[4]])

        self.assertEqual(answers, ['光合作用', '正确', '合成有机物并释放氧气'])
        self.assertEqual(post_mock.call_count, 1)

    def test_single_choice_with_punctuation_and_dunhao_is_not_rejected(self):
        """单选题选项含逗号、顿号、空格、斜杠或精确命中选项的“正确/1”时不应被误判为多选/类型不符."""
        questions = [
            {
                'type': 'single',
                'title': '如不小心将额定电压为220/36伏的变压器接入220伏直流电源，则将发生什么现象？',
                'options': 'A 正常工作\nB 一次绕组烧毁，二次侧无电压',
            },
            {
                'type': 'single',
                'title': '空载实验时将( )接在靠变压器绕组侧；短路实验时将( )接在靠变压器绕组侧。',
                'options': 'A 电压表、电流表\nB 电流表、电压表',
            },
            {
                'type': 'single',
                'title': '测得的损耗主要为（ ）；短路实验测得损耗主要为（ ）。',
                'options': 'A 铁耗、铜耗\nB 铜耗、铁耗',
            },
            {
                'type': 'single',
                'title': '某单选选项本身为数字 1 的题目',
                'options': 'A 0\nB 1\nC 2',
            },
        ]
        batch_reply = json.dumps({
            'Answers': [
                {'id': 1, 'Answer': ['一次绕组烧毁，二次侧无电压']},
                {'id': 2, 'Answer': ['电压表、电流表']},
                {'id': 3, 'Answer': ['铁耗、铜耗']},
                {'id': 4, 'Answer': ['1']},
            ]
        }, ensure_ascii=False)
        client = mock.MagicMock()
        client.chat.completions.create.return_value = SimpleNamespace(
            choices=[SimpleNamespace(message=SimpleNamespace(content=batch_reply, reasoning_content=None))]
        )
        ai = _make_ai(retry_times=3)
        with mock.patch('api.answer.OpenAI', return_value=client):
            answers = ai._query_all(questions)

        self.assertEqual(
            answers,
            ['一次绕组烧毁，二次侧无电压', '电压表、电流表', '铁耗、铜耗', '1'],
        )
        self.assertEqual(client.chat.completions.create.call_count, 1)


if __name__ == '__main__':
    unittest.main()
