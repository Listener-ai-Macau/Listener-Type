// Explicit file transcription. No claim of live microphone or hardware input.
const en = {
  entryHint: 'Import an existing WAV recording and turn it into editable text. Review it before submitting to your configured speech service.',
  emptyFile: 'This file is empty. Choose a WAV containing audio; nothing has been uploaded.',
  setupReturn:"Your selected recording stays here. Settings changes save as you edit. Close these settings to return; nothing is uploaded automatically.",setupSaveFailed:"Some settings could not be saved. Your selected recording is still here. Keep editing, or return without claiming these changes were saved.",setupCloseAnyway:"Return to my recording",
  openTextWorkspace:"Open in text workspace",textWorkspaceHint:"Opens a copy of your current transcript for styling and editing. This transcript stays here. Opening sends no text-service request; submitting there may incur its usual charges.",textWorkspaceLimit:"The text workspace accepts up to 4,000 characters. Shorten this edited copy to open it; nothing has been truncated or sent.",
  title: 'Transcribe recorded audio', close: 'Close', sampleWords: 'Listen / read the included sample · reference words, not a recognition result',
  intro: 'Turn a short recording into editable text. Choose a WAV (16 kHz, 16-bit mono, up to 60 seconds), or use the included synthetic English sample. This is file transcription, not a live microphone or Bluetooth test.',
  cost: 'Uses your currently configured direct Volcengine speech service and its usual charges. Other providers and managed accounts are not supported here yet. Nothing is uploaded until you choose Transcribe. No local model is downloaded.',
  checking: 'Checking speech setup…', statusFailed: 'Could not read speech setup. Your audio has not been submitted.',
  provider: 'This file feature currently needs direct Volcengine speech recognition. Your existing provider has not been changed.',
  setup: 'Configure your own Volcengine speech credentials before submitting a file.', ready: 'Volcengine speech recognition configured. Review your audio before submitting.',
  retry: 'Check again', settings: 'Speech settings', choose: 'Choose WAV file', sample: 'Use included sample', sampleName: 'Included synthetic English sample · 11.5 seconds',
  loading: 'Reading selected audio locally…', noFile: 'No audio selected.', submit: 'Transcribe', processing: 'Transcribing…', stop: 'Stop this request',
  result: 'Transcript', receipt: '{{source}} · {{duration}} s audio · returned in {{time}} s. File-processing time is not live recording latency.',
  retention:'Review or edit the transcript, then Copy or Save draft. Saving keeps the original transcript and edited text locally, with no audio or service request. This file result is separate from recording History.',
  copy: 'Copy transcript', copying: 'Copying…', copied: 'Copied', copyFailed: 'Could not copy. Your transcript is still here; try again.',
  discard: 'Discard this result and choose again', confirmClose:'This version of the transcript has not been copied or saved. Keep it open, or close without keeping this version?', keep: 'Keep transcript open', closeWithoutCopy:'Close without keeping',
  tooLong: 'Choose a recording up to 60 seconds (WAV up to 1.99 MB). The file was not sent.', format: 'Use an uncompressed 16 kHz, 16-bit mono WAV. The file was not sent.',
  loadFailed: 'Could not read that audio. Choose the file again.', cancelled: 'Request stopped. No result was copied or inserted.', busy: 'Another file request is still ending. Try again shortly.', recording: 'Finish your current live recording first. It has not been interrupted.',
  proxy: 'Check the configured speech-service proxy settings. This file request did not start.', empty: 'No speech was recognized. Choose another recording or try again.', timeout: 'The speech request timed out. Your selected file is still available to retry.', native: 'File recognition requires the installed Type app; this browser preview does not transcribe audio.', failed: 'The speech service could not finish this request. Check its connection and account status, then retry; your selected file stays here.',
};
type Copy = typeof en;
const zhCN: Copy = {
  entryHint: '将 WAV、MP3 或 M4A 录音转成可编辑文字。',
  emptyFile: '这个文件是空的，请重新选择包含音频的 WAV；文件尚未发送。',
  setupReturn:"已选录音会保留。设置修改时自动保存，关闭设置即可返回，不会自动上传录音。",setupSaveFailed:"部分设置未能保存。已选录音仍在，可以继续编辑，也可以直接返回；这不代表设置已保存。",setupCloseAnyway:"返回我的录音",
  openTextWorkspace:"在文字工作区打开",textWorkspaceHint:"将当前转写稿的副本带入文字工作区，供选择样式和编辑；这里的转写稿会保留。打开不请求文字服务，之后明确提交时可能产生原有服务费用。",textWorkspaceLimit:"文字工作区最多接受4,000个字符。请缩短当前编辑稿后再打开；没有截断或发送任何内容。",
  sampleWords:'听取／查看内置样例 · 参考原词，不是识别结果',
  title:'转写已有录音',close:'关闭',intro:'将短录音转成可编辑文字。选择16 kHz、16位单声道WAV，最长60秒，也可使用内置英文合成人声样例。这是文件转写，不是实时麦克风或蓝牙测试。',cost:'使用当前自行配置的火山语音服务，按该服务正常计费；此入口暂不支持其它提供商或托管账号。点击“转写”前不上传，不下载本地模型。',checking:'正在读取识别配置…',statusFailed:'无法读取识别配置；尚未提交录音。',provider:'文件转写目前仅支持自行配置的火山语音识别，没有更换你现有的提供商。',setup:'请先配置自己的火山语音凭据，再提交录音。',ready:'已配置火山语音识别，请确认录音后再提交。',retry:'重新检查',settings:'语音服务设置',choose:'选择WAV文件',sample:'使用内置样例',sampleName:'内置英文合成人声样例 · 11.5秒',loading:'正在本机读取所选录音…',noFile:'尚未选择录音。',submit:'转写',processing:'正在转写…',stop:'停止本次请求',result:'转写文字',receipt:'{{source}} · 录音{{duration}}秒 · 返回耗时{{time}}秒。文件处理耗时不代表实时录音延迟。',retention:'核对或修订转写后，可复制或明确保存成稿；只在本机保留原转写与修订稿，不保存音频、不请求服务，与录音历史独立。',copy:'复制转写',copying:'正在复制…',copied:'已复制',copyFailed:'复制失败，转写仍在，可以重试。',discard:'丢弃此结果并重新选择',confirmClose:'这份转写版本尚未复制或保存。继续保留，还是不保留此版本直接关闭？',keep:'继续保留转写',closeWithoutCopy:'不保留并关闭',tooLong:'请选择最长60秒的录音（WAV不超过1.99 MB），文件尚未发送。',format:'请使用未压缩的16 kHz、16位单声道WAV，文件尚未发送。',loadFailed:'无法读取这条录音，请重新选择。',cancelled:'已停止请求，没有复制或插入结果。',busy:'上一条文件请求尚在结束，请稍后重试。',recording:'请先正常结束正在进行的实时录音，没有中断它。',proxy:'请检查语音服务的代理配置，本次文件请求尚未启动。',empty:'没有识别到语音，可换一条录音或重试。',timeout:'识别请求超时，所选文件仍可重试。',native:'文件识别需要安装版Type，浏览器预览不会转写录音。',failed:'语音服务未能完成本次请求。请检查连接和账号状态后重试，所选文件仍在。',
};
const zhTW: Copy = {
  entryHint: '將 WAV、MP3 或 M4A 錄音轉成可編輯文字。核對錄音後，再提交給已設定的語音服務。',
  emptyFile: '這個檔案是空的，請重新選擇含有音訊的 WAV；檔案尚未傳送。',
  setupReturn:"已選錄音會保留。設定修改時自動儲存，關閉設定即可返回，不會自動上傳錄音。",setupSaveFailed:"部分設定未能儲存。已選錄音仍在，可以繼續編輯，也可以直接返回；這不代表設定已儲存。",setupCloseAnyway:"返回我的錄音",
  openTextWorkspace:"在文字工作區開啟",textWorkspaceHint:"將目前轉寫稿的副本帶入文字工作區，供選擇樣式和編輯；這裡的轉寫稿會保留。開啟不請求文字服務，之後明確提交時可能產生原有服務費用。",textWorkspaceLimit:"文字工作區最多接受4,000個字元。請縮短目前編輯稿後再開啟；沒有截斷或傳送任何內容。",
  sampleWords:'聽取／查看內建範例 · 參考原詞，不是辨識結果',
  title:'轉寫已有錄音',close:'關閉',intro:'將短錄音轉成可編輯文字。選擇16 kHz、16位元單聲道WAV，最長60秒，也可使用內建英文合成人聲範例。這是檔案轉寫，不是即時麥克風或藍牙測試。',cost:'使用目前自行設定的火山語音服務，按該服務正常計費；此入口暫不支援其他供應商或託管帳號。點擊「轉寫」前不會上傳，不下載本機模型。',checking:'正在讀取辨識設定…',statusFailed:'無法讀取辨識設定，尚未提交錄音。',provider:'檔案轉寫目前僅支援自行設定的火山語音辨識，沒有更換現有供應商。',setup:'請先設定自己的火山語音憑證，再提交錄音。',ready:'已設定火山語音辨識，請確認錄音後再提交。',retry:'重新檢查',settings:'語音服務設定',choose:'選擇WAV檔案',sample:'使用內建範例',sampleName:'內建英文合成人聲範例 · 11.5秒',loading:'正在本機讀取所選錄音…',noFile:'尚未選擇錄音。',submit:'轉寫',processing:'正在轉寫…',stop:'停止本次請求',result:'轉寫文字',receipt:'{{source}} · 錄音{{duration}}秒 · 返回耗時{{time}}秒。檔案處理耗時不代表即時錄音延遲。',retention:'核對或修訂轉寫後，可複製或明確儲存成稿；只在本機保留原轉寫與修訂稿，不儲存音訊、不請求服務，與錄音歷史獨立。',copy:'複製轉寫',copying:'正在複製…',copied:'已複製',copyFailed:'複製失敗，轉寫仍在，可以重試。',discard:'捨棄此結果並重新選擇',confirmClose:'這份轉寫版本尚未複製或儲存。繼續保留，還是不保留此版本直接關閉？',keep:'繼續保留轉寫',closeWithoutCopy:'不保留並關閉',tooLong:'請選擇最長60秒的錄音（WAV不超過1.99 MB），檔案尚未傳送。',format:'請使用未壓縮的16 kHz、16位元單聲道WAV，檔案尚未傳送。',loadFailed:'無法讀取這段錄音，請重新選擇。',cancelled:'已停止請求，沒有複製或插入結果。',busy:'上一個檔案請求尚在結束，請稍後重試。',recording:'請先正常結束正在進行的即時錄音，沒有中斷它。',proxy:'請檢查語音服務的代理設定，本次檔案請求尚未啟動。',empty:'沒有辨識到語音，可換一段錄音或重試。',timeout:'辨識請求逾時，所選檔案仍可重試。',native:'檔案辨識需要安裝版Type，瀏覽器預覽不會轉寫錄音。',failed:'語音服務未能完成本次請求。請檢查連線和帳號狀態後重試，所選檔案仍在。',
};
const ja: Copy = {
  entryHint: '既存のWAV録音を読み込み、編集できる文章にします。録音を確認してから、設定済みの音声サービスへ送信します。',
  emptyFile: 'このファイルは空です。音声を含むWAVを選び直してください。未送信です。',
  setupReturn:"選択した録音は残ります。設定の変更は自動保存されます。設定を閉じると録音に戻り、自動アップロードはしません。",setupSaveFailed:"一部の設定を保存できませんでした。選択した録音は残っています。編集を続けるか、未保存のまま録音に戻れます。",setupCloseAnyway:"録音に戻る",
  openTextWorkspace:"文字ワークスペースで開く",textWorkspaceHint:"現在の認識文のコピーを、スタイル選択と編集用に開きます。元の画面の文章は残ります。開くだけでは送信せず、そこで実行すると通常のテキストサービス料金が発生する場合があります。",textWorkspaceLimit:"文字ワークスペースは4,000文字までです。編集文を短くしてから開いてください。切り捨てや送信はしていません。",
  sampleWords:'付属音声を聴く／読む · 参考原文であり認識結果ではありません',
  title:'録音ファイルを文字にする',close:'閉じる',intro:'短い録音を編集できる文字にします。16 kHz・16ビット・モノラルのWAV（60秒まで）か、付属の英語合成音声を選べます。ファイルの認識であり、ライブマイクやBluetoothのテストではありません。',cost:'現在自分で設定したVolcengine音声サービスを通常料金で使用します。他のサービスと管理アカウントには未対応です。「文字にする」を押すまで送信せず、ローカルモデルもダウンロードしません。',checking:'音声設定を確認中…',statusFailed:'音声設定を読み取れません。録音は送信していません。',provider:'この機能は現在、直接設定したVolcengineのみに対応します。既存のサービスは変更していません。',setup:'録音を送信する前に、自分のVolcengine音声認証情報を設定してください。',ready:'Volcengineを設定済みです。録音を確認してから送信してください。',retry:'再確認',settings:'音声サービス設定',choose:'WAVファイルを選ぶ',sample:'付属サンプルを使う',sampleName:'付属の英語合成音声 · 11.5秒',loading:'選んだ録音を端末で読込中…',noFile:'録音が選ばれていません。',submit:'文字にする',processing:'認識中…',stop:'このリクエストを停止',result:'認識した文字',receipt:'{{source}} · 音声{{duration}}秒 · 応答{{time}}秒。ファイル処理時間はライブ録音の遅延とは異なります。',retention:'文字を確認・編集してからコピー、または下書きを保存できます。原文と編集文だけを端末に保存し、音声の保存やサービスへの送信はしません。録音履歴とは別です。',copy:'文字をコピー',copying:'コピー中…',copied:'コピー済み',copyFailed:'コピーできませんでした。文字は残っています。再試行できます。',discard:'結果を破棄して選び直す',confirmClose:'この版はまだコピーも保存もしていません。開いたままにするか、この版を残さず閉じますか？',keep:'開いたままにする',closeWithoutCopy:'この版を残さず閉じる',tooLong:'60秒までの録音（WAVは1.99 MBまで）を選んでください。未送信です。',format:'非圧縮16 kHz・16ビット・モノラルWAVを選んでください。未送信です。',loadFailed:'録音を読み取れません。選び直してください。',cancelled:'停止しました。結果をコピー・挿入していません。',busy:'前のリクエストを終了中です。少し待って再試行してください。',recording:'まず現在のライブ録音を通常通り終了してください。中断していません。',proxy:'音声サービスのプロキシ設定を確認してください。処理は開始していません。',empty:'音声を認識できませんでした。他の録音を選ぶか再試行してください。',timeout:'応答がタイムアウトしました。選んだファイルは再試行できます。',native:'ファイル認識にはインストール版Typeが必要です。ブラウザーのプレビューでは認識しません。',failed:'音声サービスで処理を完了できませんでした。接続とアカウントを確認して再試行してください。ファイルは残っています。',
};
const ko: Copy = {
  entryHint: '기존 WAV 녹음 파일을 가져와 편집할 수 있는 글로 바꿉니다. 녹음을 확인한 뒤 설정한 음성 서비스에 제출하세요.',
  emptyFile: '빈 파일입니다. 오디오가 있는 WAV를 다시 선택하세요. 파일은 전송하지 않았습니다.',
  setupReturn:"선택한 녹음은 그대로 유지됩니다. 설정 변경 사항은 자동 저장됩니다. 설정을 닫으면 녹음으로 돌아가며 자동으로 업로드하지 않습니다.",setupSaveFailed:"일부 설정을 저장하지 못했습니다. 선택한 녹음은 그대로 있습니다. 계속 편집하거나 저장되지 않은 상태로 녹음으로 돌아갈 수 있습니다.",setupCloseAnyway:"내 녹음으로 돌아가기",
  openTextWorkspace:"텍스트 작업 공간에서 열기",textWorkspaceHint:"현재 변환문의 복사본을 스타일 선택과 편집용으로 엽니다. 이 화면의 글은 그대로 남습니다. 열기만 하면 요청을 보내지 않으며, 거기서 실행하면 기존 텍스트 서비스 요금이 발생할 수 있습니다.",textWorkspaceLimit:"텍스트 작업 공간은 최대 4,000자입니다. 수정문을 줄인 후 여세요. 잘라내거나 보낸 내용은 없습니다.",
  sampleWords:'포함된 예제 듣기 / 읽기 · 참고 원문이며 인식 결과가 아닙니다',
  title:'녹음 파일을 텍스트로',close:'닫기',intro:'짧은 녹음을 편집 가능한 글로 바꿉니다. 16 kHz, 16비트 모노 WAV(최대 60초) 또는 포함된 영어 합성 음성 예제를 선택하세요. 파일 변환이며 실시간 마이크나 Bluetooth 테스트가 아닙니다.',cost:'현재 직접 설정한 Volcengine 음성 서비스를 일반 요금으로 사용합니다. 다른 서비스와 관리 계정은 아직 지원하지 않습니다. 변환을 누르기 전에는 업로드하지 않으며 로컬 모델도 받지 않습니다.',checking:'음성 설정 확인 중…',statusFailed:'음성 설정을 읽지 못했습니다. 녹음은 전송하지 않았습니다.',provider:'이 기능은 현재 직접 설정한 Volcengine만 지원합니다. 기존 제공자는 변경하지 않았습니다.',setup:'녹음을 보내기 전에 본인의 Volcengine 음성 인증 정보를 설정하세요.',ready:'Volcengine이 설정되어 있습니다. 녹음을 확인한 뒤 제출하세요.',retry:'다시 확인',settings:'음성 서비스 설정',choose:'WAV 파일 선택',sample:'포함된 예제 사용',sampleName:'포함된 영어 합성 음성 · 11.5초',loading:'선택한 녹음을 기기에서 읽는 중…',noFile:'선택한 녹음이 없습니다.',submit:'변환',processing:'변환 중…',stop:'이번 요청 중지',result:'변환한 글',receipt:'{{source}} · 음성 {{duration}}초 · 응답 {{time}}초. 파일 처리 시간은 실시간 녹음 지연이 아닙니다.',retention:'변환한 글을 확인하고 수정한 다음 복사하거나 초안으로 저장하세요. 원문과 수정문만 기기에 보관하며 오디오를 저장하거나 서비스 요청을 보내지 않습니다. 녹음 기록과 별개입니다.',copy:'변환한 글 복사',copying:'복사 중…',copied:'복사됨',copyFailed:'복사하지 못했습니다. 글은 남아 있으니 다시 시도하세요.',discard:'결과 버리고 다시 선택',confirmClose:'이 버전은 아직 복사하거나 저장하지 않았습니다. 계속 열어 두거나 이 버전을 남기지 않고 닫을까요?',keep:'계속 열어 두기',closeWithoutCopy:'이 버전을 남기지 않고 닫기',tooLong:'최대 60초 녹음(WAV 최대 1.99 MB)을 선택하세요. 파일은 보내지 않았습니다.',format:'비압축 16 kHz, 16비트 모노 WAV를 사용하세요. 파일은 보내지 않았습니다.',loadFailed:'녹음을 읽지 못했습니다. 다시 선택하세요.',cancelled:'요청을 중지했습니다. 결과를 복사하거나 삽입하지 않았습니다.',busy:'이전 요청을 종료 중입니다. 잠시 뒤 다시 시도하세요.',recording:'먼저 현재 실시간 녹음을 정상 종료하세요. 녹음을 중단하지 않았습니다.',proxy:'음성 서비스 프록시 설정을 확인하세요. 요청은 시작하지 않았습니다.',empty:'음성이 인식되지 않았습니다. 다른 녹음이나 재시도를 선택하세요.',timeout:'요청 시간이 초과되었습니다. 선택한 파일로 다시 시도할 수 있습니다.',native:'파일 인식에는 설치된 Type 앱이 필요합니다. 브라우저 미리보기는 인식하지 않습니다.',failed:'음성 서비스가 요청을 완료하지 못했습니다. 연결 및 계정 상태를 확인하고 다시 시도하세요. 선택한 파일은 남아 있습니다.',
};
const longAudioMessages = {
  en: { intro: 'Turn an existing recording into editable text. WAV must be 16 kHz, 16-bit mono; MP3 and M4A use available system codecs. This is file transcription, not a live microphone or Bluetooth test.', compressedHint: 'MP3 and M4A are converted on this computer using available system codecs; long recordings may use substantial memory. Nothing is uploaded until Transcribe.', longPlan: 'This recording needs {{count}} separate speech-service requests and their usual charges; retries may cost more. Adjacent segments overlap by one second; check repeated words and segment boundaries. Previously completed segments stay available if a later request fails.', partialTitle: 'Completed segments — recording not finished', partialProgress: '{{done}} of {{total}} segments processed (including any marked unrecognized). Continue to process the rest; completed segments will not be sent again.', containerLimit: 'This recording is too large for WAV conversion. No audio was sent or shortened.', tooLong: 'The speech service rejected this segment as too long. The selected recording and completed segments are retained.', longReceipt: '{{source}} · {{duration}} s audio · {{time}} s total reported service processing, excluding pauses and retries.', unrecognizedCount: '{{count}} segment(s) were marked unrecognized. Check those timestamps against the original audio.', resume: 'Continue remaining segments', copyPartial: 'Copy completed segments', partialCopied: 'Completed segments copied', discardPartial: 'Choose a different recording…', discardPartialConfirm: 'Discard the completed segments from this window and choose another recording?', discardPartialConfirmButton: 'Discard and choose again', partialClose: 'Closing ends this transcription and discards the unsent audio and current progress. Text you already copied or saved remains available.', tooLongToSave: 'This text exceeds the 100,000-character draft limit. You can copy it in full; it has not been shortened.', emptySegmentHint: 'No speech was recognized in {{range}}. Retry it, or mark it as unrecognized and check the original recording later.', emptySegmentMarker: '[No speech recognized; check the original audio]', skipEmptySegment: 'Mark this segment unrecognized' },
  zhCN: { intro: '将已有录音转成可编辑文字。WAV 需为 16 kHz、16 位单声道；MP3 和 M4A 使用本机可用的系统解码器。这是文件转写，不是实时麦克风或蓝牙测试。', compressedHint: 'MP3 和 M4A 使用本机可用的系统解码器转换；长录音可能占用较多内存。点击“转写”前不会上传。', longPlan: '这段录音需要 {{count}} 段独立语音服务请求，并按服务商规则计费；重试可能产生额外费用。相邻片段重叠 1 秒，请检查边界处的重复词语；后续请求失败时已完成的片段会保留。', partialTitle: '已完成的片段——整段录音尚未完成', partialProgress: '已处理 {{done}} / {{total}} 段（包括标记为未识别的片段）。继续时只处理剩余片段，不会重发已完成的片段。', containerLimit: '这段录音超出 WAV 容器的转换范围；没有发送或截断音频。', tooLong: '语音服务拒绝了超长片段；已选录音和已完成片段仍在。', longReceipt: '{{source}} · 录音 {{duration}} 秒 · 已返回片段的服务处理耗时合计 {{time}} 秒，不含暂停与重试。', unrecognizedCount: '有 {{count}} 段被标记为未识别，请按时间核对原录音。', resume: '继续转写剩余片段', copyPartial: '复制已完成片段', partialCopied: '已复制完成片段', discardPartial: '选择其他录音…', discardPartialConfirm: '丢弃此窗口中已完成的片段并重新选择录音？', discardPartialConfirmButton: '丢弃并重新选择', partialClose: '关闭会结束本次转写并丢弃未发送的音频和当前进度；已复制或保存的文字仍保留。', tooLongToSave: '这份文字超过成稿的 100,000 字符限制，可以完整复制；没有截断。', emptySegmentHint: '{{range}} 未识别到语音。可以重试，或标记为未识别并稍后核对原录音。', emptySegmentMarker: '[未识别到语音，请核对原录音]', skipEmptySegment: '标记该段未识别' },
  zhTW: { intro: '將已有錄音轉成可編輯文字。WAV 需為 16 kHz、16 位元單聲道；MP3 和 M4A 使用本機可用的系統解碼器。這是檔案轉寫，不是即時麥克風或藍牙測試。', compressedHint: 'MP3 和 M4A 使用本機可用的系統解碼器轉換；長錄音可能佔用較多記憶體。點選「轉寫」前不會上傳。', longPlan: '這段錄音需要 {{count}} 段獨立語音服務請求，並依服務商規則計費；重試可能產生額外費用。相鄰片段重疊 1 秒，請檢查邊界處的重複詞語；後續請求失敗時已完成片段會保留。', partialTitle: '已完成的片段——整段錄音尚未完成', partialProgress: '已處理 {{done}} / {{total}} 段（包括標記為未辨識的片段）。繼續時只處理剩餘片段，不會重送已完成的片段。', containerLimit: '這段錄音超出 WAV 容器的轉換範圍；沒有傳送或截斷音訊。', tooLong: '語音服務拒絕了過長片段；已選錄音和已完成片段仍在。', longReceipt: '{{source}} · 錄音 {{duration}} 秒 · 已返回片段的服務處理耗時合計 {{time}} 秒，不含暫停與重試。', unrecognizedCount: '有 {{count}} 段被標記為未辨識，請按時間核對原錄音。', resume: '繼續轉寫剩餘片段', copyPartial: '複製已完成片段', partialCopied: '已複製完成片段', discardPartial: '選擇其他錄音…', discardPartialConfirm: '丟棄此視窗中已完成的片段並重新選擇錄音？', discardPartialConfirmButton: '丟棄並重新選擇', partialClose: '關閉會結束本次轉寫並丟棄未傳送的音訊和目前進度；已複製或儲存的文字仍保留。', tooLongToSave: '這份文字超過成稿的 100,000 字元限制，可以完整複製；沒有截斷。', emptySegmentHint: '{{range}} 未辨識到語音。可以重試，或標記為未辨識並稍後核對原錄音。', emptySegmentMarker: '[未辨識到語音，請核對原錄音]', skipEmptySegment: '標記該段未辨識' },
  ja: { intro: '録音ファイルを編集できる文字にします。WAV は 16 kHz・16 ビット・モノラル、MP3 / M4A は端末のデコーダーを使います。リアルタイムのマイクや Bluetooth のテストではありません。', compressedHint: 'MP3 / M4A は端末のデコーダーで変換します。長い録音は多くのメモリを使う場合があります。文字起こしを押すまでアップロードしません。', longPlan: '{{count}} 区間分の音声サービスへの独立したリクエストと通常料金が発生します。再試行には追加料金がかかる場合があります。隣接区間は 1 秒重複するため、境界の重複語を確認してください。途中で失敗しても完了区間は残ります。', partialTitle: '完了した区間 — 録音全体は未完了', partialProgress: '{{done}} / {{total}} 区間を処理済み（未認識とした区間を含む）。続行時は残りのみを処理し、完了済み区間を再送しません。', containerLimit: 'この録音は WAV 容器の変換範囲を超えています。送信も切り取りもしていません。', tooLong: '音声サービスが長すぎる区間を拒否しました。録音と完了区間は残っています。', longReceipt: '{{source}} · 音声 {{duration}} 秒 · 返却済み区間のサービス処理時間合計 {{time}} 秒（一時停止・再試行を除く）。', unrecognizedCount: '{{count}} 区間が未認識として記録されています。時刻を見て原音を確認してください。', resume: '残りの区間を続行', copyPartial: '完了区間をコピー', partialCopied: '完了区間をコピーしました', discardPartial: '別の録音を選択…', discardPartialConfirm: 'この画面の完了区間を破棄して別の録音を選びますか？', discardPartialConfirmButton: '破棄して選び直す', partialClose: '閉じると今回の処理が終了し、未送信の音声と進行状況が破棄されます。コピーまたは保存済みの文字は残ります。', tooLongToSave: '文字が下書きの 100,000 文字制限を超えています。全文をコピーできます。切り取っていません。', emptySegmentHint: '{{range}} は音声を認識できませんでした。再試行するか、未認識として記録して後で原音を確認してください。', emptySegmentMarker: '[音声を認識できませんでした。原音を確認してください]', skipEmptySegment: 'この区間を未認識とする' },
  ko: { intro: '녹음 파일을 수정할 수 있는 글로 바꿉니다. WAV는 16 kHz, 16비트 모노여야 하며 MP3 / M4A는 시스템 디코더를 사용합니다. 실시간 마이크나 Bluetooth 테스트가 아닙니다.', compressedHint: 'MP3 / M4A는 시스템 디코더로 기기에서 변환합니다. 긴 녹음은 메모리를 많이 사용할 수 있습니다. 변환을 누르기 전에는 업로드하지 않습니다.', longPlan: '{{count}}개 구간의 별도 음성 서비스 요청과 일반 요금이 발생하며 재시도 시 추가 요금이 들 수 있습니다. 인접 구간이 1초 겹치므로 경계의 중복 단어를 확인하세요. 이후 요청이 실패해도 완료 구간은 유지됩니다.', partialTitle: '완료된 구간 — 전체 녹음은 미완료', partialProgress: '{{done}} / {{total}}개 구간 처리됨(미인식 표시 포함). 계속하면 나머지만 처리하며 완료된 구간을 다시 보내지 않습니다.', containerLimit: '이 녹음은 WAV 컨테이너 변환 범위를 초과합니다. 전송하거나 잘라내지 않았습니다.', tooLong: '음성 서비스가 너무 긴 구간을 거부했습니다. 선택한 녹음과 완료된 구간은 유지됩니다.', longReceipt: '{{source}} · 오디오 {{duration}}초 · 반환된 구간의 서비스 처리 시간 합계 {{time}}초(일시 중지 및 재시도 제외).', unrecognizedCount: '{{count}}개 구간이 미인식으로 표시되었습니다. 시간에 맞춰 원본을 확인하세요.', resume: '나머지 구간 계속', copyPartial: '완료된 구간 복사', partialCopied: '완료 구간 복사됨', discardPartial: '다른 녹음 선택…', discardPartialConfirm: '이 창의 완료 구간을 버리고 다른 녹음을 선택할까요?', discardPartialConfirmButton: '버리고 다시 선택', partialClose: '닫으면 이번 변환이 끝나고 보내지 않은 오디오와 현재 진행 상태가 사라집니다. 이미 복사하거나 저장한 글은 유지됩니다.', tooLongToSave: '텍스트가 초안의 100,000자 제한을 초과합니다. 전체를 복사할 수 있으며 잘라내지 않았습니다.', emptySegmentHint: '{{range}}에서 음성을 인식하지 못했습니다. 다시 시도하거나 미인식으로 표시하고 나중에 원본을 확인하세요.', emptySegmentMarker: '[음성을 인식하지 못함. 원본 오디오를 확인하세요]', skipEmptySegment: '이 구간을 미인식으로 표시' },
};
const localFileMessages = {
  "en": {
    "chooseRecording": "Choose a recording",
    "localReady": "{{model}} · Transcribed on this computer",
    "localFormatHint": "WAV uses 16 kHz, 16-bit mono. MP3 and M4A use the available local codecs.",
    "localLongPlan": "{{count}} segments will be processed on this computer. The time ranges overlap by one second. Completed segments remain available if a later one stops.",
    "localReceipt": "{{source}} · {{duration}} s audio · {{time}} s of local processing",
    "supportedProviders": "Choose a local Windows model or a directly configured Volcengine service.",
    "providerChanged": "The speech provider changed. Use the original provider to continue a partial transcript.",
    "localModelUnavailable": "The local model could not be opened. Check the installed speech model in Settings.",
    "localFailed": "Local transcription failed. The selected recording is still available."
  },
  "zhCN": {
    "chooseRecording": "选择录音文件",
    "localReady": "{{model}} · 在本机转写",
    "localFormatHint": "WAV 需为 16 kHz、16 位单声道。MP3 和 M4A 通过本机解码。",
    "localLongPlan": "将在本机分 {{count}} 段转写，相邻片段重叠 1 秒。途中停止时保留已完成的片段。",
    "localReceipt": "{{source}} · 录音 {{duration}} 秒 · 本机处理 {{time}} 秒",
    "supportedProviders": "请选择 Windows 本地模型或直接配置的火山语音服务。",
    "providerChanged": "识别服务已更改。切回原服务，即可继续转写已处理一部分的录音。",
    "localModelUnavailable": "本地模型无法加载。请在设置中检查本地语音模型。",
    "localFailed": "本机转写未完成，所选录音仍在。"
  },
  "zhTW": {
    "chooseRecording": "選擇錄音檔案",
    "localReady": "{{model}} · 在本機轉寫",
    "localFormatHint": "WAV 須為 16 kHz、16 位元單聲道。MP3 和 M4A 透過本機解碼。",
    "localLongPlan": "將在本機分 {{count}} 段轉寫，相鄰片段重疊 1 秒。中途停止時保留已完成的片段。",
    "localReceipt": "{{source}} · 錄音 {{duration}} 秒 · 本機處理 {{time}} 秒",
    "supportedProviders": "請選擇 Windows 本機模型或直接設定的火山語音服務。",
    "providerChanged": "辨識服務已變更。切回原服務，即可繼續轉寫已處理一部分的錄音。",
    "localModelUnavailable": "無法載入本機模型。請在設定中檢查本機語音模型。",
    "localFailed": "本機轉寫未完成，所選錄音仍在。"
  },
  "ja": {
    "chooseRecording": "録音ファイルを選ぶ",
    "localReady": "{{model}} · この端末で文字起こし",
    "localFormatHint": "WAV は 16 kHz・16 ビット・モノラル。MP3 / M4A は端末のデコーダーを使います。",
    "localLongPlan": "端末で {{count}} 区間に分けて文字にします。区間は 1 秒ずつ重なります。中断しても処理済みの区間は残ります。",
    "localReceipt": "{{source}} · 音声 {{duration}} 秒 · 端末での処理 {{time}} 秒",
    "supportedProviders": "Windows のローカルモデルまたは直接設定した Volcengine を選んでください。",
    "providerChanged": "音声認識サービスが変更されました。元のサービスに戻すと途中から続けられます。",
    "localModelUnavailable": "ローカルモデルを読み込めません。設定でモデルを確認してください。",
    "localFailed": "ローカル認識を完了できませんでした。録音ファイルの選択は保持されています。"
  },
  "ko": {
    "chooseRecording": "녹음 파일 선택",
    "localReady": "{{model}} · 이 기기에서 변환",
    "localFormatHint": "WAV는 16 kHz, 16비트 모노를 사용합니다. MP3와 M4A는 기기에서 디코딩합니다.",
    "localLongPlan": "이 기기에서 {{count}}개 구간으로 처리합니다. 구간은 1초씩 겹칩니다. 중단되어도 완료된 구간은 남습니다.",
    "localReceipt": "{{source}} · 오디오 {{duration}}초 · 기기 처리 {{time}}초",
    "supportedProviders": "Windows 로컬 모델 또는 직접 설정한 Volcengine 서비스를 선택하세요.",
    "providerChanged": "음성 인식 서비스가 변경되었습니다. 기존 서비스로 돌아가야 이어서 변환할 수 있습니다.",
    "localModelUnavailable": "로컬 모델을 열지 못했습니다. 설정에서 음성 모델을 확인하세요.",
    "localFailed": "로컬 변환을 완료하지 못했습니다. 선택한 파일은 남아 있습니다."
  }
};

export const audioFileTranslations = {
  en: { ...en, ...longAudioMessages.en, ...localFileMessages.en, chooseCompressed: 'Choose MP3 or M4A', compressedTooLong: 'Choose a recording up to 60 seconds. No audio was sent or shortened.', compressedFormat: 'This MP3 or M4A could not be decoded on this computer. Try another file or a compatible WAV. Nothing was sent.' },
  zhCN: { ...zhCN, ...longAudioMessages.zhCN, ...localFileMessages.zhCN, chooseCompressed: '选择 MP3 或 M4A', compressedTooLong: '请选择最长 60 秒的录音；没有发送或截断音频。', compressedFormat: '本机无法解码这个 MP3 或 M4A。请换一个文件或使用符合要求的 WAV；尚未发送。' },
  zhTW: { ...zhTW, ...longAudioMessages.zhTW, ...localFileMessages.zhTW, chooseCompressed: '選擇 MP3 或 M4A', compressedTooLong: '請選擇最長 60 秒的錄音；沒有傳送或截斷音訊。', compressedFormat: '本機無法解碼此 MP3 或 M4A。請換個檔案或使用符合要求的 WAV；尚未傳送。' },
  ja: { ...ja, ...longAudioMessages.ja, ...localFileMessages.ja, chooseCompressed: 'MP3 または M4A を選択', compressedTooLong: '60秒以内の録音を選択してください。音声は送信も切り取りもしていません。', compressedFormat: 'この端末で MP3 / M4A をデコードできません。別のファイルか対応する WAV を選んでください。送信していません。' },
  ko: { ...ko, ...longAudioMessages.ko, ...localFileMessages.ko, chooseCompressed: 'MP3 또는 M4A 선택', compressedTooLong: '60초 이내 녹음을 선택하세요. 오디오는 전송하거나 잘라내지 않았습니다.', compressedFormat: '이 컴퓨터에서 MP3 / M4A를 디코딩할 수 없습니다. 다른 파일이나 지원되는 WAV를 선택하세요. 전송하지 않았습니다.' },
};
