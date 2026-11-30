const en = {
  layoutPurpose: 'What should the key do?', useFixedText: 'Use this fixed text', otherKeyAction: 'Set another key action',
  otherKeyHint: 'Choose a key action below. The supplied text stays in the fixed-text option.',
  editLayout: 'Edit layout', practiceTitle: 'Practice the keys', backToSaved: 'Back to saved text', backToText: 'Back to text', backToAudio: 'Back to audio transcription',
  fixedTextEntry: 'Use as a fixed key phrase…', styleSummary: 'Writing style · {{style}} · Change…',
  speechTitle: 'Speech recognition service', textTitle: 'Text processing service', textDescription: 'Choose a service, then enter the login, key or model information it requires.',
};
export const guidedSetupMessages = {
  en,
  'zh-CN': {
    layoutPurpose: '这次要设置什么', useFixedText: '使用这段固定文字', otherKeyAction: '配置其它按键功能',
    otherKeyHint: '在下面选择按键动作。带入的文字保留在“固定文字”选项里。',
    editLayout: '编辑布局', practiceTitle: '按键练习', backToSaved: '返回已保存文字', backToText: '返回文字处理', backToAudio: '返回录音转写',
    fixedTextEntry: '设为按键固定短语…', styleSummary: '文字风格 · {{style}} · 点击更改',
    speechTitle: '语音识别服务', textTitle: '文字处理服务', textDescription: '选择服务后，填写它要求的登录、密钥或模型信息。',
  },
  'zh-TW': {
    layoutPurpose: '這次要設定什麼', useFixedText: '使用這段固定文字', otherKeyAction: '設定其他按鍵功能',
    otherKeyHint: '在下方選擇按鍵動作。帶入的文字保留在「固定文字」選項中。',
    editLayout: '編輯配置', practiceTitle: '按鍵練習', backToSaved: '返回已儲存文字', backToText: '返回文字處理', backToAudio: '返回錄音轉寫',
    fixedTextEntry: '設為按鍵固定短語…', styleSummary: '文字風格 · {{style}} · 點擊變更',
    speechTitle: '語音辨識服務', textTitle: '文字處理服務', textDescription: '選擇服務後，填寫它要求的登入、金鑰或模型資訊。',
  },
  ja: {
    layoutPurpose: 'キーの用途', useFixedText: 'この定型文を使う', otherKeyAction: '別のキー操作を設定',
    otherKeyHint: '下でキー操作を選びます。取り込んだ文章は定型文の選択肢に残ります。',
    editLayout: 'キー設定を編集', practiceTitle: 'キーを練習', backToSaved: '保存した文章に戻る', backToText: '文章の処理に戻る', backToAudio: '録音の文字起こしに戻る',
    fixedTextEntry: 'キーの定型文として使う…', styleSummary: '文章スタイル · {{style}} · 変更…',
    speechTitle: '音声認識サービス', textTitle: '文章処理サービス', textDescription: 'サービスを選び、必要なログイン、キー、モデルの情報を設定します。',
  },
  ko: {
    layoutPurpose: '설정할 키 용도', useFixedText: '이 고정 문구 사용', otherKeyAction: '다른 키 기능 설정',
    otherKeyHint: '아래에서 키 동작을 선택하세요. 가져온 글은 고정 문구 옵션에 남습니다.',
    editLayout: '키 배치 편집', practiceTitle: '키 연습', backToSaved: '저장한 글로 돌아가기', backToText: '텍스트 처리로 돌아가기', backToAudio: '녹음 변환으로 돌아가기',
    fixedTextEntry: '키의 고정 문구로 사용…', styleSummary: '문체 · {{style}} · 변경…',
    speechTitle: '음성 인식 서비스', textTitle: '텍스트 처리 서비스', textDescription: '서비스를 선택하고 필요한 로그인, 키 또는 모델 정보를 입력하세요.',
  },
} satisfies Record<string, typeof en>;
