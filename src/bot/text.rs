//! Every fixed text the bot shows the person, in one table, in the person's language
//! (Japanese). A later language is one more column here and a choice in [`Text::render`]; no
//! fixed text shown in Discord is written anywhere else.
//!
//! A table entry is a whole message. A `{name}` in it is a hole filled with a value: a count, or
//! another table entry's text. The model's own answer text is not fixed text and is not here.

use super::Stopped;
use crate::makiba::{ANSWER_OFF, EXPLAIN_OFF, LATER_AWAY};
use crate::order::Item;
use crate::store::Observation;

/// One entry of the table: the name it is found by and its Japanese template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub name: &'static str,
    pub ja: &'static str,
}

const fn e(name: &'static str, ja: &'static str) -> Entry {
    Entry { name, ja }
}

const TABLE: &[Entry] = &[
    e(
        "working",
        "処理中です…（停止ボタンか、{stop_words}と送ると全て停止できます）",
    ),
    e(
        "closed",
        "ゲートが閉じています：kureha は停止しました。再び開くには{resume_words}と送ってください。",
    ),
    e("unknown_button", "不明なボタンです"),
    e(
        "old_button",
        "このボタンは、古い記録を戻す前か、kureha を更新する前のものなので、もう使えません。何もしていません。いまの状態を見るには{page_words}と送ってください。",
    ),
    e("stop_label", "停止"),
    e("already_stopped", "すでに停止しています。"),
    e(
        "already_stopped_left",
        "すでに停止しています。ただし、モデルのプロセス{left}件（pid: {pids}）の終了をまだ確認できていません。",
    ),
    e(
        "stopped",
        "停止しました。ゲートを閉じました。待機中の送信を{cancelled}件取り消し、モデルのプロセス{asked}件に停止を依頼しました。再び開くには{resume_words}と送ってください。",
    ),
    e(
        "stopped_left",
        "停止しました。ゲートを閉じました。待機中の送信を{cancelled}件取り消し、モデルのプロセス{asked}件に停止を依頼しました。{left}件は時間内に確認できませんでした。再び開くには{resume_words}と送ってください。",
    ),
    e(
        "stop_drop_unsaved",
        "取り消した送信のうち{n}件は記録できませんでした。kureha を再起動してゲートを開くと、それらが送られることがあります。",
    ),
    e(
        "stop_gate_unsaved",
        "ゲートを閉じたことを記録できませんでした。kureha を再起動すると、ゲートが開いた状態で始まることがあります。",
    ),
    e(
        "stop_count_unsaved",
        "停止で取り消したものの数を記録できませんでした。kureha を再起動してから再開すると、その返信の数は少なく出ることがあります。",
    ),
    // Before the reply to a stop word that was read back from the DM.
    e(
        "stopped_late",
        "{when}に送られた停止の言葉を、つながっていなかったため、遅れて受け取りました。",
    ),
    e(
        "dm_unread",
        "Discord の DM を{minutes}分読み返せていません。つながっていなかった間に停止の言葉が送られていても、まだ分かりません。停止するには、もう一度{stop_words}と送ってください。このあとも試し続け、停止の言葉が見つかったときだけお知らせします。",
    ),
    e("already_open", "ゲートはすでに開いています。"),
    e(
        "resumed",
        "再開しました。停止で取り消した送信は{sends}件（うち判断待ち一覧のDM {notices}件）、停止を依頼したモデルのプロセスは{calls}件でした。取り消した送信は、停止のときに記録できなかったとお伝えしたものを除き、送りません。",
    ),
    e(
        "resumed_reminders",
        "再開しました。停止で取り消した送信は{sends}件（うち判断待ち一覧のDM {notices}件）、停止を依頼したモデルのプロセスは{calls}件でした。取り消した送信は、頼まれていたお知らせとその確認、それに停止のときに記録できなかったとお伝えしたものを除き、送りません。",
    ),
    // In place of the two above, with makiba not connected (kureha#413).
    e(
        "resumed_alone",
        "再開しました。停止で取り消した送信は{sends}件、停止を依頼したモデルのプロセスは{calls}件でした。取り消した送信は、停止のときに記録できなかったとお伝えしたものを除き、送りません。",
    ),
    e(
        "resumed_reminders_alone",
        "再開しました。停止で取り消した送信は{sends}件、停止を依頼したモデルのプロセスは{calls}件でした。取り消した送信は、頼まれていたお知らせとその確認、それに停止のときに記録できなかったとお伝えしたものを除き、送りません。",
    ),
    e(
        "resume_failed",
        "ゲートを開いたことを記録できなかったため、ゲートは閉じたままです。詳細は kureha のログにあります。",
    ),
    e("note_done", "完了しました。"),
    e("note_failed", "失敗しました。"),
    e("note_stopped", "停止しました。"),
    e(
        "talk_stopped",
        "停止したので、答えていません。もう一度送ってください。",
    ),
    e(
        "model_failed",
        "モデルの処理に失敗しました。詳細は kureha のログにあります。",
    ),
    e(
        "cap_reached",
        "今日のモデル呼び出しの上限（{cap}回）に達したため、回答できません。上限は明日の0時（この端末のローカル時刻）にリセットされます。",
    ),
    e(
        "source_unreadable",
        "makiba を{minutes}分以上読めていません。判断待ちが増えていても気づけない状態です。kureha が受け取ったエラー：{error}",
    ),
    e(
        "source_recovered",
        "makiba をまた読めるようになりました。現在の判断待ちは{pending}件です。",
    ),
    e(
        "mail_unreadable",
        "メールフォルダを{minutes}分以上読めていません。返信待ちを見落とすかもしれません。kureha が受け取ったエラー：{error}",
    ),
    e(
        "mail_recovered",
        "メールフォルダをまた読めるようになりました。",
    ),
    e(
        "mail_folder_recovered",
        "メールフォルダ {folder} をまた読めるようになりました。",
    ),
    e(
        "mail_unjudged",
        "まだ判断できていないメールのスレッド {n}件：メールに使うモデル呼び出しの今日の分を使い切ったため、返信が必要か確認していません。明日の0時（この端末のローカル時刻）を過ぎると、順に確認します。",
    ),
    e(
        "pending_head",
        "makiba に新しい判断待ちが{new}件あります。現在の判断待ちを、決めると進められる作業の多さの順に並べました：",
    ),
    e(
        "pending_head_unordered",
        "makiba に新しい判断待ちが{new}件あります。どの判断待ちにも、決めると進められる作業の数がなかったため、順位は付けず、依頼の古い順に並べました：",
    ),
    e(
        "pending_head_counted",
        "makiba に新しい判断待ちが{new}件あります。現在の判断待ちは全部で{total}件です。現在の判断待ちを、決めると進められる作業の多さの順に並べました：",
    ),
    e(
        "pending_head_counted_unordered",
        "makiba に新しい判断待ちが{new}件あります。現在の判断待ちは全部で{total}件です。どの判断待ちにも、決めると進められる作業の数がなかったため、順位は付けず、依頼の古い順に並べました：",
    ),
    e(
        "morning_head",
        "朝の判断待ち一覧です。後回しにしたものを除いて、現在の判断待ちは{total}件です。決めると進められる作業の多さの順に並べました：",
    ),
    e(
        "morning_head_unordered",
        "朝の判断待ち一覧です。後回しにしたものを除いて、現在の判断待ちは{total}件です。どの判断待ちにも、決めると進められる作業の数がなかったため、順位は付けず、依頼の古い順に並べました：",
    ),
    e(
        "pending_more",
        "…ほか{n}件（makiba の画面で全て見られます）",
    ),
    e(
        "pending_closed_untold",
        "お知らせできていなかった判断待ちが{n}件ありました。どれもすでに片づいています。",
    ),
    e(
        "pending_footer",
        "ここからは回答できません。回答は、あなた自身のシェルでの `makiba answer` で行います。",
    ),
    e(
        "pending_line",
        "{n}. {part} #{id} {project} {task}   依頼: {asked}",
    ),
    e("pending_affects", "影響: {affects}"),
    e("pending_alone", "単独で着手可能にする数: {alone}"),
    e(
        "pending_decide",
        "{line}   決めること: {heading}   推奨回答: {recommended}",
    ),
    e("pending_why", "   なぜ今: {why}"),
    e("later_hour_label", "1時間後"),
    e("later_morning_label", "明日9:00"),
    e(
        "later_made",
        "⏰ 判断待ち{n}件を{at}にもう一度お知らせします。",
    ),
    e(
        "later_gone",
        "⚪ この判断待ちはもう残っていないため、後回しにしませんでした。",
    ),
    e("later_away", LATER_AWAY),
    e(
        "later_failed",
        "⚠️ 後回しを記録できませんでした。詳細は kureha のログにあります。",
    ),
    e("no_reply_label", "返信不要にする"),
    e(
        "no_reply_done",
        "返信不要にしました。このメールを一覧から外し、下書きももう出しません。同じやり取りに新しいメールが来たら、改めて判断します。",
    ),
    e(
        "no_reply_cancelled",
        "送信 {sends} を取り消しました。記録も送信もしていません。",
    ),
    e(
        "no_reply_send_left",
        "送信 {sends} はもう取り消せません（今の kureha は記録するだけで、実際には誰にも送っていません）。",
    ),
    e(
        "no_reply_already",
        "このメールは、もう返信不要にしてあります。",
    ),
    e(
        "no_reply_gone",
        "このメールは、もう返信待ちの一覧にありません。",
    ),
    e(
        "no_reply_failed",
        "記録に書けなかったため、返信不要にしていません。詳細は kureha のログにあります。",
    ),
    e("returned_head", "後回しにした判断待ちの時間になりました："),
    e(
        "page_link",
        "画面を開くリンクです（1度だけ、この端末の中でだけ開けます。新しいリンクが要るときは{page_words}と送ってください）：{url}",
    ),
    e("page_unavailable", "画面はいま開けません。"),
    e(
        "page_link_forwarded",
        "画面を開くリンクです（1度だけ開けます。kureha が動いている端末か、そこへ SSH 転送をつないだ端末で開けます。新しいリンクが要るときは{page_words}と送ってください）：{url}",
    ),
    e(
        "page_port_taken",
        "kureha の「{page}」の画面を開けません。127.0.0.1 の {port} 番は、ほかのプログラムが使っています。そのプログラムを止めるか、設定ファイルの KUREHA_PAGE_PORT を別の番号にして、kureha を再起動してください（パソコン側の転送の番号も合わせてください）。",
    ),
    e(
        "page_port_taken_approval",
        "kureha の「{page}」の画面を開けません。127.0.0.1 の {port} 番は、ほかのプログラムが使っています。そのプログラムを止めるか、設定ファイルの KUREHA_PAGE_PORT を別の番号にして、kureha を再起動してください（パソコン側の転送の番号も合わせてください）。下書きは引き続き DM でお届けします。「このまま承認」が付いた下書きは承認できます。付いていないもの（本文が長いなど）は、画面が開くようになるまで承認できません。",
    ),
    e(
        "page_port_taken_proposals",
        "kureha の「{page}」の画面を開けません。127.0.0.1 の {port} 番は、ほかのプログラムが使っています。そのプログラムを止めるか、設定ファイルの KUREHA_PAGE_PORT を別の番号にして、kureha を再起動してください（パソコン側の転送の番号も合わせてください）。直るまで、新しい項目の提案は止まります。",
    ),
    e(
        "page_port_wrong",
        "設定ファイルの KUREHA_PAGE_PORT を読めないため、画面は開きません。1024 から 49148 までの数字（ブラウザが使わせない番号を除く）を1つ書いて、kureha を再起動してください。`kureha doctor` でも確かめられます。下書きは引き続き DM でお届けします（「このまま承認」が付いていないものは、直るまで承認できません）。新しい項目の提案は、直るまで止まります。",
    ),
    e(
        "returned_line",
        "{part} #{id}   プロジェクト: {project}   タスク: {task}",
    ),
    e("part_answer", "回答"),
    e("part_merge", "マージ"),
    e("part_hand_merge", "手動マージ"),
    e("absent", "なし"),
    e("age_unknown", "時刻不明"),
    e("ago_seconds", "{n}秒前"),
    e("ago_minutes", "{n}分前"),
    e("ago_hours", "{n}時間前"),
    e("ago_days", "{n}日前"),
    // The laid-out DM (`layout.rs`), which is put together from these; `**` is Discord's bold.
    e(
        "laid_head",
        "**makiba に新しい判断待ちが{new}件あります**（いま全部で{total}件）",
    ),
    e("laid_order", "決めると進む作業の多い順です。{framed}"),
    e(
        "laid_order_by_age",
        "どの判断待ちにも、決めると進む作業の数がないため、依頼の古い順です。{framed}",
    ),
    e("laid_framed", "新しいものを先に、1件ずつ枠に入れています。"),
    e("laid_waiting", "🔵 判断待ち"),
    e("laid_gone", "⚪ 残っていません"),
    e(
        "laid_state",
        "{state} ・ {part} #{id} ・ {project} ・ 依頼 {asked}",
    ),
    e(
        "laid_state_ranked",
        "{state} ・ {rank}番目 ・ {part} #{id} ・ {project} ・ 依頼 {asked}",
    ),
    e("laid_question", "**質問**"),
    e("laid_question_rest", "**質問の続き**"),
    e("laid_subject", "**マージするもの**"),
    e("laid_question_none", "質問は、makiba に書かれていません"),
    e(
        "laid_question_cut",
        "質問が長いため、ここで切りました。続きは makiba の画面で読めます。",
    ),
    e(
        "laid_rest_cut",
        "長いため、途中で切りました。全部は出ていない行が{n}行あります。続きは makiba の画面で読めます。",
    ),
    e("laid_yes", "はい"),
    e("laid_no", "いいえ"),
    e("laid_recommend", "推奨：{answer}"),
    e("laid_recommend_none", "推奨は、makiba に書かれていません"),
    e(
        "laid_reason_none",
        "推奨の理由は、makiba に書かれていません",
    ),
    e("laid_if_yes", "**「はい」なら**"),
    e("laid_if_no", "**「いいえ」なら**"),
    e("laid_unwritten", "makiba には書かれていません"),
    e("laid_checks", "**自動の検査とレビュー**"),
    e("laid_warnings", "**注意**"),
    e("laid_background", "背景を読む（{n}文字）"),
    e(
        "laid_background_cut",
        "背景を読む（{n}文字のうち、はじめの{kept}文字）",
    ),
    e("laid_background_none", "背景は、makiba に書かれていません"),
    e(
        "laid_background_left_out",
        "背景（{n}文字）は、ここに出していません。makiba の画面で読めます。",
    ),
    e("laid_original", "makiba の元の質問と背景（原文）"),
    e(
        "laid_original_about",
        "回答は、この元の質問への回答になります",
    ),
    e(
        "laid_original_left_out",
        "makiba の元の質問と背景（原文）は、ここに出していません。makiba の画面で読めます。",
    ),
    e(
        "laid_cut",
        "長いため、ここで切りました。続きは makiba の画面で読めます。",
    ),
    e(
        "laid_facts",
        "決めると進む作業：{affects}件（これだけを待っているもの {alone}件）",
    ),
    e("laid_why", "AI の見立て（確かめていません）：{why}"),
    e("laid_why_left_out", "AI の見立ては、長さのため省きました。"),
    e("laid_others_told", "前にお知らせした判断待ち {n}件"),
    e("laid_others", "ほかの判断待ち {n}件"),
    e("laid_short_new", "新しい判断待ち"),
    e(
        "laid_short_rest",
        "質問には、ここに出していない行が{n}行あります。makiba の画面で読めます。",
    ),
    e("laid_short_recommend", "推奨：**{answer}**"),
    e(
        "laid_short_origin",
        "{part} #{id} ・ {project} ・ 依頼 {asked}",
    ),
    e("laid_short_affects", "決めると進む作業 {affects}件"),
    e(
        "laid_short_leads",
        "{rank}. 「はい」「いいえ」で起きること（#{id}）",
    ),
    e(
        "laid_later",
        "この通知の新しい判断待ち {n}件を、あとで知らせ直す",
    ),
    e(
        "laid_unreadable",
        "makiba に新しい判断待ちが{n}件あります。内容をここに出せないため、makiba の画面で見てください。",
    ),
    e(
        "laid_gone_title",
        "この判断待ちは、もう makiba に残っていません",
    ),
    e(
        "laid_gone_when",
        "{at} に確かめました。ほかの場所で回答されたか、取り下げられたか、質問が変わったかは、kureha には分かりません。",
    ),
    e(
        "laid_gone_rest",
        "この通知のほかの新しい判断待ち {n}件も、もう makiba に残っていません。",
    ),
    e(
        "laid_gone_all",
        "この通知のボタンで後回しにできた判断待ちは、もう makiba に残っていません。",
    ),
    // The laid-out morning list and returned entry (`layout_morning.rs`, kureha#273).
    e("laid_weekdays", "月火水木金土日"),
    e("laid_list_head", "朝の一覧 ・ {day}（{weekday}）"),
    e("laid_count_entries", "判断待ち **{n}件**"),
    e("laid_count_replies", "返信が必要なメール **{n}件**"),
    e("laid_count_unread", "読めなかったメール **{n}件**"),
    e(
        "laid_count_unjudged",
        "まだ判断できていないメール **{n}件**",
    ),
    e("laid_count_awaited", "返信待ち **{n}件**"),
    e("laid_list_entries", "🔵 判断待ち {n}件"),
    e(
        "laid_list_order",
        "後回しにしたものを除き、決めると進む作業の多い順です。",
    ),
    e(
        "laid_list_order_by_age",
        "後回しにしたものを除き、依頼の古い順です。どれにも、決めると進む作業の数がないためです。",
    ),
    e("laid_list_stalled", "⚠ 滞留中：{reasons}"),
    e("laid_list_alone", "（これだけを待っているもの {alone}件）"),
    e(
        "laid_list_leads_left_out",
        "{n}件の「はい」「いいえ」で起きることは、ここに出していません。makiba の画面で読めます。",
    ),
    e("laid_list_later", "上の判断待ち {n}件を、あとで知らせ直す"),
    e(
        "laid_list_gone",
        "⚪ この一覧の判断待ちは、もう makiba に残っていません",
    ),
    e(
        "laid_list_unreadable",
        "朝の一覧の内容をここに出せません。判断待ちは makiba の画面で見てください。",
    ),
    // In place of `laid_list_unreadable`, with makiba not connected (kureha#413).
    e(
        "laid_list_unreadable_alone",
        "朝の一覧の内容をここに出せません。",
    ),
    // The reminders that are told and not done (kureha#375).
    e("laid_count_open", "済んでいないお知らせ **{n}件**"),
    e("laid_open", "🔔 済んでいないお知らせ {n}件"),
    e(
        "laid_open_about",
        "済んだら、そのお知らせの DM で「済んだ」を押してください。「お知らせ」と送ると出る一覧からも押せます。",
    ),
    e("laid_open_told", "{at} のお知らせ"),
    e("laid_open_again", "{at} に、もう一度お知らせします"),
    e("laid_mail_replies", "✉️ 返信が必要なメール {n}件"),
    e(
        "laid_mail_unread",
        "⚠️ 読めずに判断できなかったメール {n}件",
    ),
    e(
        "laid_mail_unread_about",
        "本文を読み取れなかったため、返信が必要か確認していません",
    ),
    e(
        "laid_mail_unjudged",
        "🕒 まだ判断できていないメールのスレッド {n}件",
    ),
    e(
        "laid_mail_unjudged_about",
        "メールに使うモデル呼び出しの今日の分を使い切りました。明日の0時（この端末のローカル時刻）を過ぎると、順に確認します。",
    ),
    e("laid_mail_awaited", "⏳ 返信待ち {n}件"),
    e(
        "laid_mail_awaited_about",
        "自分が最後に送って{days}日以上たったスレッド",
    ),
    e("laid_mail_unnamed", "件名なし"),
    e("laid_mail_received", "{at}に受信"),
    e("laid_mail_sent", "{at}に送信、{days}日待ち"),
    e("laid_mail_more", "…ほか{n}件"),
    // The yes and no buttons of an entry (`answer.rs`, drawn by `layout.rs`).
    e("answer_state_sending", "⏳ makiba の返事待ち"),
    e("answer_state_taken", "✅ 回答済み"),
    e("answer_state_refused", "↩️ 回答は未記録"),
    e("answer_state_unknown", "❓ 結果が不明"),
    e("answer_state_pressed", "ボタンでの回答"),
    e(
        "answer_sending_title",
        "「{answer}」を makiba に送っています",
    ),
    e(
        "answer_sending",
        "記録されたことを、まだ確認できていません。結果はここに出ます。",
    ),
    e("answer_taken_title", "回答済み：{answer}"),
    e(
        "answer_taken",
        "{at}、Discord のボタンで回答しました。makiba に記録されています。",
    ),
    e("answer_next", "**このあと**"),
    e("answer_refused_title", "回答は記録していません"),
    e(
        "answer_refused_changed",
        "この DM のあとで、質問の内容が変わりました。今の内容は、あなた自身のシェルで確かめられます：`makiba answer`",
    ),
    e(
        "answer_refused_gone",
        "makiba は今、この回答を受け付けません。もう回答されたか、取り下げられたか、「はい」にできなくなった可能性があります。あなた自身のシェルで確かめてください：`makiba answer`",
    ),
    e(
        "answer_refused_denied",
        "makiba は、ここからの回答を受け付けませんでした。あなた自身のシェルで回答してください：`makiba answer`",
    ),
    e(
        "answer_refused_too_old",
        "この makiba は古く、ボタンでの回答に対応していません。あなた自身のシェルで回答してください：`makiba answer`",
    ),
    e(
        "answer_unknown_title",
        "「{answer}」が記録されたかどうか、わかりません",
    ),
    e(
        "answer_unknown",
        "{at} に押しましたが、makiba の返事を受け取れませんでした。kureha からは送り直しません。まだ判断待ちかどうかを、あなた自身のシェルで確かめてください：`makiba answer`",
    ),
    e(
        "answer_not_sent",
        "⚠️ 「{answer}」は送っていません。もう一度押せます。",
    ),
    // The same where the buttons are off by now, and where the entry is gone.
    e(
        "answer_not_sent_off",
        "⚠️ 前に押した「{answer}」は送っていません。回答は、あなた自身のシェルでの `makiba answer` で行います。",
    ),
    e(
        "answer_not_sent_gone",
        "⚠️ 前に押した「{answer}」は送っていません。",
    ),
    // A DM whose own layout can no longer be shown.
    e(
        "answer_least_not_sent",
        "⚠️ ボタンでの回答のうち、送っていないものがあります。",
    ),
    e(
        "answer_least_waiting",
        "この通知の判断待ちのうち、{n}件はボタンで回答されていません。内容をここに出せないため、makiba の画面で見てください。",
    ),
    e(
        "answer_least_unreadable",
        "この通知の内容と、ボタンでの回答の結果を、ここに出せません。まだ判断待ちのものは、makiba の画面で読めます。",
    ),
    e(
        "answer_no_buttons",
        "🔒 この判断待ちには、「はい」「いいえ」のボタンがありません。回答は、あなた自身のシェルでの `makiba answer` で行います。",
    ),
    e(
        "answer_footer",
        "「はい」「いいえ」のボタンは、押すとすぐ makiba に送られ、取り消せません。あなた自身のシェルでの `makiba answer` でも回答できます。",
    ),
    e(
        "answer_footer_mixed",
        "「はい」「いいえ」のボタンは、押すとすぐ makiba に送られ、取り消せません。「はい」「いいえ」が付いていない判断待ちは、ここからは回答できません。回答は、あなた自身のシェルでの `makiba answer` で行います。",
    ),
    e(
        "answer_footer_others",
        "ほかの判断待ちは、ここからは回答できません。回答は、あなた自身のシェルでの `makiba answer` で行います。",
    ),
    e("answer_off", ANSWER_OFF),
    // In place of `answer_off`, with makiba not connected (kureha#413).
    e(
        "answer_off_alone",
        "回答は送っていません。ボタンでの回答は、いま使えない設定です。",
    ),
    e(
        "answer_gate_closed",
        "回答は送っていません。kureha は停止しています。再び開くには「resume」か「再開」と送り、そのあとでもう一度押してください。",
    ),
    e(
        "answer_no_card",
        "回答は送っていません。このボタンは、いまの kureha の記録にありません。同じ通知が2つ届いているときは、新しいほうのボタンを使ってください。または、あなた自身のシェルでの `makiba answer` で回答してください。",
    ),
    e(
        "answer_card_closed",
        "この判断待ちのボタンは、もう押されています。この回答は送っていません。",
    ),
    e(
        "answer_not_yet_sent",
        "回答は送っていません。この通知が届いたことを、kureha がまだ記録していません。少し待ってから、もう一度押してください。同じ通知がもう一度届いたら、新しいほうのボタンを使ってください。あなた自身のシェルでの `makiba answer` でも回答できます。",
    ),
    e(
        "answer_failed",
        "記録に書けなかったため、回答は送っていません。詳細は kureha のログにあります。",
    ),
    // The buttons that ask for the PIN, their form, and the lock (`pin.rs`).
    e("answer_pin_yes", "はい（PIN）"),
    e("answer_pin_no", "いいえ（PIN）"),
    e(
        "answer_pin_needed",
        "🔑 この判断待ちの回答には PIN が要ります。「はい（PIN）」か「いいえ（PIN）」を押すと、PIN の入力欄が開きます。",
    ),
    e(
        "answer_footer_pin",
        "PIN を入れて送ると makiba に送られ、取り消せません。PIN は Discord を通って届き、PIN を知った人は誰でも回答できます。あなた自身のシェルでの `makiba answer` でも回答できます。",
    ),
    e(
        "answer_footer_pin_mixed",
        "PIN を入れて送ると makiba に送られ、取り消せません。PIN は Discord を通って届き、PIN を知った人は誰でも回答できます。「はい（PIN）」「いいえ（PIN）」が付いていない判断待ちは、ここからは回答できません。回答は、あなた自身のシェルでの `makiba answer` で行います。",
    ),
    e(
        "answer_footer_both",
        "「はい」「いいえ」のボタンは、押すとすぐ makiba に送られます。「（PIN）」の付いたボタンは、PIN を入れて送ると makiba に送られます。どちらも取り消せません。PIN は Discord を通って届き、PIN を知った人は誰でも回答できます。あなた自身のシェルでの `makiba answer` でも回答できます。",
    ),
    e(
        "answer_footer_both_mixed",
        "「はい」「いいえ」のボタンは、押すとすぐ makiba に送られます。「（PIN）」の付いたボタンは、PIN を入れて送ると makiba に送られます。どちらも取り消せません。PIN は Discord を通って届き、PIN を知った人は誰でも回答できます。どちらのボタンも付いていない判断待ちは、ここからは回答できません。回答は、あなた自身のシェルでの `makiba answer` で行います。",
    ),
    e("answer_form_title", "#{id} に「{answer}」と回答"),
    e("answer_form_label", "PIN（6桁以上の数字）"),
    e("answer_form_hint", "この欄だけに入れてください"),
    e(
        "answer_pin_wrong",
        "PIN が違います。回答は送っていません。あと{n}回続けて間違えると、回答のボタンがすべて使えなくなります。",
    ),
    e(
        "answer_pin_locked",
        "回答は送っていません。PIN が5回続けて違ったため、回答のボタンはすべて使えなくしてあります。元に戻すには、kureha が動いている端末で `kureha pin unlock` を実行してください。",
    ),
    e(
        "answer_form_old",
        "回答は送っていません。この入力欄はもう使えません。もう一度ボタンを押してください。",
    ),
    e(
        "answer_pin_gone",
        "回答は送っていません。PIN がいま変更されました。もう一度押してください。",
    ),
    e("answer_locked_state", "🔴 回答のボタンを停止中"),
    e(
        "answer_locked_title",
        "回答のボタンを、すべて使えなくしました",
    ),
    e(
        "answer_locked",
        "PIN が5回続けて違いました。心当たりがなければ、誰かがあなたの Discord を使っているかもしれません。元に戻すには、kureha が動いている端末で `kureha pin unlock` を実行してください。PIN も変えるなら `kureha pin set` です。それまで、回答はあなた自身のシェルでの `makiba answer` で行います。",
    ),
    e(
        "pin_in_dm",
        "数字だけのメッセージは PIN かもしれないため、記録せず、AI にも渡していません。PIN は、回答のボタンで開く入力欄にだけ入れてください。PIN を送ってしまったときは、このメッセージを消し、kureha が動いている端末で `kureha pin set` を実行して変えてください。",
    ),
    // The button that asks for more explanation, and the DM that brings it (kureha#276).
    e("explain_button", "もっと説明"),
    e("explain_state", "もっと詳しい説明"),
    e("explain_state_newer", "💬 新しい通知に移しました"),
    e(
        "explain_sending",
        "💬 もっと詳しい説明を、makiba に頼んでいます。",
    ),
    e(
        "explain_asked",
        "💬 {at}、もっと詳しい説明を makiba に頼みました。届いたら、新しい通知でお知らせします。",
    ),
    e(
        "explain_unknown",
        "❓ {at}、もっと詳しい説明を頼みましたが、makiba に届いたかどうかわかりません。kureha からは頼み直しません。説明が届けば、新しい通知でお知らせします。",
    ),
    e(
        "explain_refused_changed",
        "↩️ 説明は頼んでいません。この DM のあとで、質問の内容が変わりました。今の内容は、あなた自身のシェルで確かめられます：`makiba answer`",
    ),
    e(
        "explain_refused",
        "↩️ makiba は、説明の依頼を受け付けませんでした。あなた自身のシェルで確かめてください：`makiba answer`",
    ),
    e(
        "explain_not_sent",
        "⚠️ 説明は、まだ頼んでいません。もう一度押せます。",
    ),
    e("explain_not_sent_off", "⚠️ 説明は、まだ頼んでいません。"),
    e(
        "explain_newer",
        "頼んだ説明が届きました。この判断待ちは、説明の付いた新しい通知から回答してください。",
    ),
    e("explain_head", "**💬 頼んだ説明が届きました**"),
    e("explain_fold", "頼んだ説明を読む（AI の文、{n}文字）"),
    e(
        "explain_fold_cut",
        "頼んだ説明を読む（AI の文、{n}文字のうち、はじめの{kept}文字）",
    ),
    e(
        "explain_cut",
        "長いため、ここで切りました。続きは、あなた自身のシェルでの `makiba answer` で読めます。",
    ),
    e("explain_plain", "**頼んだ説明**（AI の文）"),
    // The replies to a press that was not even written down.
    e("explain_off", EXPLAIN_OFF),
    // In place of `explain_off`, with makiba not connected (kureha#413).
    e(
        "explain_off_alone",
        "説明は頼んでいません。ボタンは、いま使えない設定です。",
    ),
    e(
        "explain_gate_closed",
        "説明は頼んでいません。kureha は停止しています。再び開くには「resume」か「再開」と送り、そのあとでもう一度押してください。",
    ),
    e(
        "explain_locked",
        "説明は頼んでいません。PIN が5回続けて違ったため、このボタンも使えなくしてあります。元に戻すには、kureha が動いている端末で `kureha pin unlock` を実行してください。",
    ),
    e(
        "explain_no_card",
        "説明は頼んでいません。このボタンは、いまの kureha の記録にありません。同じ通知が2つ届いているときは、新しいほうのボタンを使ってください。",
    ),
    e(
        "explain_not_yet_sent",
        "説明は頼んでいません。この通知が届いたことを、kureha がまだ記録していません。少し待ってから、もう一度押してください。",
    ),
    e(
        "explain_closed",
        "この判断待ちには、もう回答のボタンが押されています。説明は頼んでいません。",
    ),
    e(
        "explain_already",
        "この判断待ちの説明は、もう頼んであります。もう一度は頼んでいません。",
    ),
    // Said to yes and no as well.
    e(
        "explain_replaced",
        "説明の付いた新しい通知が届いています。そちらのボタンを使ってください。",
    ),
    e(
        "explain_failed",
        "記録に書けなかったため、説明は頼んでいません。詳細は kureha のログにあります。",
    ),
    // The returned entry (`layout_morning.rs`).
    e(
        "laid_returned_head",
        "**⏰ 後回しにした判断待ちの時間になりました**",
    ),
    e(
        "laid_returned_later",
        "この判断待ちを、もう一度あとで知らせ直す",
    ),
    e(
        "laid_returned_unstated",
        "この判断待ちの文は、もう makiba に出ていません。下は kureha の記録にある分だけです。いまの状態は makiba の画面で確かめられます。",
    ),
    e(
        "laid_returned_unread",
        "kureha が起動してから makiba をまだ読めていないため、質問の文を出せません。makiba の画面で読めます。",
    ),
    e(
        "laid_returned_shared",
        "makiba の2つの一覧に同じ番号の判断待ちがあり、どちらを後回しにしたか分からないため、質問の文を出していません。makiba の画面で両方を読めます。",
    ),
    e(
        "laid_returned_unreadable",
        "後回しにした判断待ちの時間になりました。内容をここに出せないため、makiba の画面で見てください。",
    ),
    // What kureha says itself, laid out (`layout/said.rs`): the state lines first.
    e("say_unread", "🔴 読めていません ・ {what}"),
    e("say_back", "🟢 元に戻りました ・ {what}"),
    e("say_check", "🟡 確かめてください ・ {what}"),
    e("say_cap", "🟡 上限に達しました ・ {what}"),
    e("say_failed_what", "🔴 失敗しました ・ {what}"),
    e("say_unused", "🟡 使っていません ・ {what}"),
    e("say_closed_page", "🔴 開けません ・ {what}"),
    e("say_can_open", "🔵 開けます ・ {what}"),
    e(
        "say_refused_host",
        "🟡 接続を断りました ・ モデルのネットワーク",
    ),
    e("say_stopped", "🔴 停止中 ・ ゲートは閉じています"),
    e("say_open", "🟢 動いています ・ ゲートは開いています"),
    e("say_unsaved", "🟡 記録できませんでした ・ 停止"),
    e("say_working", "🔵 処理中"),
    e("say_over", "⚪ 終わりました"),
    e("say_failed", "🔴 終わりました"),
    e("say_mail", "メール"),
    e("say_model", "モデル"),
    e("say_model_calls", "モデルの呼び出し"),
    e("say_money", "モデルの利用額"),
    e("say_checks", "下書きの検査"),
    e("say_screen", "画面"),
    e("say_about_you", "あなたについて"),
    e("say_methods", "下書きの書き方"),
    e("say_nothing", "何も書かれていません"),
    e("say_working_on", "回答を作っています…"),
    e(
        "say_working_stop",
        "停止ボタンか、{stop_words}と送ると、全て停止できます。",
    ),
    e("say_closed", "いまは回答できません"),
    e("say_stop_cancelled", "取り消した待機中の送信：**{n}件**"),
    e(
        "say_stop_asked",
        "停止を依頼したモデルのプロセス：**{n}件**",
    ),
    e(
        "say_stop_left",
        "終了をまだ確認できていないモデルのプロセス：**{n}件**",
    ),
    e("say_pids", "そのプロセスの番号（pid）：{pids}"),
    e("say_reopen", "再び開くには{resume_words}と送ってください。"),
    e("say_resumed", "再開しました。"),
    e("say_resumed_head", "**停止で止めたもの**"),
    e(
        "say_resumed_sends",
        "取り消した送信：**{sends}件**（うち、お知らせの DM **{notices}件**）",
    ),
    e(
        "say_resumed_never_but",
        "取り消した送信は、頼まれていたお知らせとその確認、それに停止のときに記録できなかったとお伝えしたものを除き、送りません。",
    ),
    e(
        "say_resumed_never",
        "取り消した送信は、停止のときに記録できなかったとお伝えしたものを除き、送りません。",
    ),
    // A start on an older record that was put back (kureha#475). It can arrive after a resume, so none
    // of it says how the gate stands now.
    e("say_put_back", "止めた状態で始めました"),
    e(
        "say_put_back_why",
        "古い記録が戻されたか、kureha が更新されたためです。",
    ),
    e(
        "say_put_back_held",
        "送信待ちを{sends}件取り消し、承認を{approvals}件無効にしました。送るには、もう一度承認してください。下書きは、再開したあとにお見せします。",
    ),
    e(
        "say_put_back_since",
        "この記録のあとにしたことを、kureha は覚えていません。",
    ),
    e(
        "say_put_back_sent",
        "すでに送ったものが、まだに見えることがあります。承認の前に確かめてください。",
    ),
    e(
        "say_put_back_edited",
        "画面で直した文は、直す前の下書きに戻っています。",
    ),
    e(
        "say_put_back_forgotten",
        "忘れさせたもの（`kureha forget`）が戻っていることがあります。もう一度忘れさせてください。再開の前なら、モデルには渡りません。",
    ),
    e(
        "say_put_back_pin",
        "PIN の間違いで止まった答えのボタンが、また使えることがあります。",
    ),
    e(
        "say_put_back_deleted",
        "消したばかりのお知らせが{n}件あります。「お知らせ」と送ると一覧に出て、消してから24時間までは元に戻せます（再開の前でも戻せます）。",
    ),
    e(
        "say_put_back_next",
        "まだ再開していなければ、確かめてから「再開」と送ってください。",
    ),
    e("say_resume_failed", "再開できませんでした"),
    e("say_no_answer", "回答を作れませんでした"),
    e("say_cap_title", "今日は、もう回答できません"),
    e(
        "say_cap_calls",
        "今日のモデル呼び出しの上限（**{cap}回**）に達しました。",
    ),
    e(
        "say_cap_reset",
        "上限は明日の0時（この端末のローカル時刻）にリセットされます。",
    ),
    e(
        "say_unread_makiba",
        "makiba を{minutes}分以上読めていません",
    ),
    e(
        "say_unread_makiba_means",
        "判断待ちが増えていても、気づけない状態です。",
    ),
    e(
        "say_unread_mail",
        "メールフォルダを{minutes}分以上読めていません",
    ),
    e(
        "say_unread_mail_means",
        "返信待ちを見落とすかもしれません。",
    ),
    e("say_error", "**kureha が受け取ったエラー**"),
    e(
        "say_unread_next",
        "また読めるようになったら、お知らせします。",
    ),
    e("say_back_makiba", "makiba をまた読めるようになりました"),
    e("say_back_pending", "いまの判断待ちは **{n}件** です。"),
    e("say_stale", "「{connector}」を、しばらく読めていません"),
    e("say_stale_at", "最後に読めたのは **{at}** です。"),
    e("say_silent", "新しいメールが届いていません"),
    e("say_silent_since", "**{at}** から、届いていません。"),
    e(
        "say_silent_check",
        "メールを取ってくるプログラムを確認してください。",
    ),
    e("say_silent_back", "新しいメールがまた届きました"),
    e("say_unfetched", "🔴 取ってこられていません ・ {what}"),
    e("say_known", "🟢 確かめられました ・ {what}"),
    e(
        "say_fetch_stale",
        "メールを、しばらく取ってこられていません",
    ),
    e(
        "say_fetch_stale_at",
        "最後に取ってこられたのは **{at}** です。その後に届いたメールは、kureha にはまだ見えていないかもしれません。",
    ),
    e(
        "say_fetch_why_none",
        "理由は分かっていません。メールを取ってくるプログラムが止まっていないか、確認してください。",
    ),
    e(
        "say_fetch_why_signed_out",
        "メールのアカウントにログインできませんでした。パスワードを変えたあとなどに起きます。メールを取ってくるプログラムの、ログインの設定を確認してください。",
    ),
    e(
        "say_fetch_why_permission",
        "メールを取ってくるプログラムに許可されている範囲が、必要な範囲と合っていません。足りない場合も、多すぎる場合もあります。許可の設定を確認してください。",
    ),
    e(
        "say_fetch_why_limit",
        "メールの量か、取ってくる回数が、上限を超えました。しばらく待っても続くときは、取ってくるメールの範囲を狭めるか、取ってくる間隔を長くしてください。",
    ),
    e(
        "say_fetch_why_unreachable",
        "メールのサービスにつながりませんでした。この端末がネットワークにつながっているか、確認してください。つながっているときは、サービス側の障害かもしれないので、しばらく待ってください。",
    ),
    e(
        "say_fetch_why_format",
        "受け取った内容が決まった形と違うため、読み取れませんでした。メールを取ってくるプログラムに新しいバージョンがないか、確認してください。",
    ),
    e(
        "say_fetch_why_other",
        "メールを取ってくるのに失敗しました。くわしい理由は kureha には届いていません。メールを取ってくるプログラムのログを確認してください。",
    ),
    e(
        "say_fetch_never",
        "メールを取ってこられた記録が、まだありません",
    ),
    e(
        "say_fetch_never_since",
        "{minutes}分以上待ちましたが、一度も記録されていません。",
    ),
    e("say_fetch_next", "確かめられたら、お知らせします。"),
    e(
        "say_fetch_unread",
        "メールを取ってこられているか、{minutes}分以上確かめられていません",
    ),
    e(
        "say_fetch_unread_means",
        "メールが止まっていても、気づけない状態です。",
    ),
    e(
        "say_fetch_missing",
        "メールを取ってくるプログラムが残すはずの記録が、見つからないか、開けません。プログラムが動いているかと、設定ファイルの KUREHA_MAIL_STATUS に書いた場所が合っているかを、確認してください。",
    ),
    e(
        "say_fetch_content",
        "メールを取ってくるプログラムが残した記録の中身を、読み取れません。記録の書き方が、kureha の README の説明と合っているか、確認してください。",
    ),
    e(
        "say_fetch_ahead",
        "メールを取ってくるプログラムが残した記録の時刻が、いまより先になっています。この端末の時計が合っているか、確認してください。",
    ),
    e(
        "say_fetch_known",
        "メールを取ってこられた記録を、確かめられました",
    ),
    e(
        "say_fetch_known_at",
        "最後に取ってこられたのは **{at}** です。",
    ),
    // The same of the file with the events (`calendar.rs`, kureha#444).
    e("say_calendar", "カレンダー"),
    e("say_events_stale", "予定を、しばらく取ってこられていません"),
    e(
        "say_events_stale_at",
        "最後に取ってこられたのは **{at}** です。そのあとに変わった予定は、kureha にはまだ見えていないかもしれません。",
    ),
    e(
        "say_events_why_none",
        "理由は分かっていません。予定を取ってくるプログラムが止まっていないか、確認してください。",
    ),
    e(
        "say_events_why_signed_out",
        "カレンダーのアカウントにログインできませんでした。パスワードを変えたあとなどに起きます。予定を取ってくるプログラムの、ログインの設定を確認してください。",
    ),
    e(
        "say_events_why_permission",
        "予定を取ってくるプログラムに許可されている範囲が、必要な範囲と合っていません。足りない場合も、多すぎる場合もあります。許可の設定を確認してください。",
    ),
    e(
        "say_events_why_limit",
        "予定の量か、取ってくる回数が、上限を超えました。しばらく待っても続くときは、取ってくる予定の範囲を狭めるか、取ってくる間隔を長くしてください。",
    ),
    e(
        "say_events_why_unreachable",
        "カレンダーのサービスにつながりませんでした。この端末がネットワークにつながっているか、確認してください。つながっているときは、サービス側の障害かもしれないので、しばらく待ってください。",
    ),
    e(
        "say_events_why_format",
        "受け取った内容が決まった形と違うため、読み取れませんでした。予定を取ってくるプログラムに新しいバージョンがないか、確認してください。",
    ),
    e(
        "say_events_why_other",
        "予定を取ってくるのに失敗しました。くわしい理由は kureha には届いていません。予定を取ってくるプログラムのログを確認してください。",
    ),
    e(
        "say_events_never",
        "予定を取ってこられた記録が、まだありません",
    ),
    e(
        "say_events_unread",
        "予定のファイルを、{minutes}分以上読めていません",
    ),
    e(
        "say_events_unread_means",
        "そのあいだに変わった予定は、朝の一覧に出ません。",
    ),
    e(
        "say_events_missing",
        "予定を取ってくるプログラムが残すはずのファイルが、見つからないか、開けません。プログラムが動いているかと、KUREHA_CALENDAR に書いた場所が合っているかを、確認してください。",
    ),
    e(
        "say_events_content",
        "予定のファイルの中身を読み取れません。書き方が、kureha の README の説明と合っているか、確認してください。",
    ),
    e(
        "say_events_ahead",
        "予定のファイルに書かれた、最後に取ってこられた時刻が、いまより先になっています。この端末の時計が合っているか、確認してください。",
    ),
    e(
        "say_events_place",
        "KUREHA_CALENDAR に書いた場所は使えません。/ から始まる、ファイルそのものの場所を書いてください。リンクは使えません。",
    ),
    e("say_events_known", "予定のファイルを読めました"),
    // The events of the day in the morning list (kureha#444).
    e("laid_count_events", "今日の予定 **{n}件**"),
    e("laid_events", "📅 今日の予定 {n}件"),
    e(
        "laid_events_as_of",
        "{at} に取ってきた内容です。そのあとの変更は入っていません。",
    ),
    e(
        "laid_events_partial",
        "今日の予定の全部は取ってこられていません。ほかにもあるかもしれません。",
    ),
    e("laid_events_unknown", "今日の予定は分かりません"),
    e(
        "laid_events_unknown_since",
        "今日の予定は分かりません（最後に取ってこられたのは {at}）",
    ),
    e("laid_event_unnamed", "題名なし"),
    e("laid_event_all_day", "終日"),
    e("laid_event_all_days", "終日（{from}〜{to}）"),
    e("calendar_none", "記録している予定はありません。"),
    e(
        "mail_status_unused",
        "KUREHA_MAIL_STATUS は使いません。メールフォルダ（KUREHA_MAIL_DIR）が設定されていないためです",
    ),
    e("say_money_title", "モデルの呼び出しを止めました"),
    e("say_check_unused", "使っていない検査があります"),
    e("say_check_in_use", "検査をまた使っています"),
    e("say_host_title", "許可していないホストへの接続を断りました"),
    e(
        "say_host_tried",
        "モデルの子プロセスが、つなごうとしたホスト：",
    ),
    e("say_host_unnamed", "名前として読めない宛先"),
    e(
        "say_host_add",
        "モデルのサインインの更新などに要るホストなら、`KUREHA_MODEL_API_HOSTS` に足してください。",
    ),
    e("say_hosts", "いま許可しているホスト：{hosts}"),
    e("say_port", "kureha の「{page}」の画面を開けません"),
    e(
        "say_port_taken",
        "127.0.0.1 の **{port}番** は、ほかのプログラムが使っています。",
    ),
    e(
        "say_port_fix",
        "**直すには**\n1. そのプログラムを止めるか、設定ファイルの `KUREHA_PAGE_PORT` を別の番号にする\n2. kureha を再起動する",
    ),
    e(
        "say_port_forward",
        "番号を変えるときは、パソコン側の転送の番号も合わせてください。",
    ),
    e(
        "say_port_until_drafts",
        "**直るまで、下書きは**：引き続き DM でお届けします。「このまま承認」が付いたものは承認できます。付いていないもの（本文が長いなど）は、承認できません。",
    ),
    e(
        "say_port_until_proposals",
        "**直るまで、新しい項目の提案は**：止まります。",
    ),
    e(
        "say_port_wrong",
        "設定ファイルの `KUREHA_PAGE_PORT` を読めません",
    ),
    e(
        "say_port_wrong_fix",
        "画面は開きません。\n**直すには**\n1. 1024 から 49148 までの数字（ブラウザが使わせない番号を除く）を1つ書く\n2. kureha を再起動する\n`kureha doctor` でも確かめられます。",
    ),
    e("say_link", "画面を開くリンク"),
    e("say_link_about_you", "「あなたについて」を開くリンク"),
    e("say_link_methods", "「下書きの書き方」を開くリンク"),
    e("say_waits", "**待っているもの：**{what}"),
    e("say_waits_pending", "判断待ち {n}件"),
    e("say_waits_none", "判断待ちはありません"),
    e("say_waits_list", "判断待ちの一覧"),
    // In place of `say_waits`, with makiba not connected (kureha#360).
    e("say_shows_told", "**見られるもの：**今日お伝えしたこと"),
    e("say_waits_rows", "確認待ちの項目 {n}件"),
    e("say_waits_about_you", "「あなたについて」の項目"),
    e(
        "say_waits_confirmed",
        "確認待ちの項目はありません（確認済みの項目を直せます）",
    ),
    e("say_waits_methods", "承認待ちの候補 {n}件"),
    e(
        "say_link_here",
        "**開ける場所：**kureha が動いている端末の中だけ",
    ),
    e(
        "say_link_forwarded",
        "**開ける場所：**kureha が動いている端末か、そこへ SSH 転送をつないだ端末",
    ),
    e("say_link_once", "**開ける回数：**1度だけ"),
    e(
        "say_link_new",
        "新しいリンクが要るときは{page_words}と送ってください。",
    ),
    // A run with no model (`no_model.rs`, kureha#335).
    e("no_model_state", "🔴 モデルを動かしていません"),
    e("no_model_title", "モデルなしで動いています"),
    e(
        "no_model_run",
        "KUREHA_DESK_DIR や KUREHA_MAIL_DIR のフォルダ、KUREHA_CALENDAR のファイルのフォルダをモデルに読ませないため、この起動ではモデルを動かしません。",
    ),
    e("no_model_repair", "直し方"),
    e("no_model_restart", "直したら kureha を再起動してください。"),
    e("no_model_stops", "止まるもの"),
    e("no_model_stops_answers", "質問への回答"),
    e("no_model_stops_mail", "新しいメールに返信が必要かの判断"),
    e("no_model_stops_drafts", "下書き"),
    e("no_model_goes_on", "続くもの"),
    e("no_model_on_mail", "メールの読み込み"),
    e("no_model_on_pending", "判断待ち"),
    e("no_model_on_list", "朝の一覧"),
    e("no_model_on_put_off", "後回しにしたもの"),
    e("no_model_on_sends", "承認した送信"),
    e("no_model_on_buttons", "回答ボタン"),
    e("no_model_on_pages", "画面"),
    e("no_model_on_backups", "バックアップ"),
    e("no_model_on_stop", "停止と再開"),
    e("no_model_meanwhile", "その間に届いたメール"),
    e(
        "no_model_mail_later",
        "再起動のあと、判断の対象になるものを順に判断します。",
    ),
    e(
        "no_model_mail_old",
        "そのときに日付が 7 日より古いメールは対象になりません。",
    ),
    e("no_model_log", "くわしい理由は kureha のログにあります。"),
    e("no_model_answer_title", "回答できません"),
    e(
        "no_model_answer",
        "いまはモデルを動かしていないため、回答できません。",
    ),
    e(
        "no_model_answer_again",
        "直して kureha を再起動したら、もう一度送ってください。",
    ),
    e(
        "no_model_answer_unrecorded",
        "このメッセージは記録していません。",
    ),
    e(
        "no_model_key",
        "先に、調べもの係のフォルダ（KUREHA_DESK_DIR）に鍵があれば、その鍵のファイルを消してください（直したあとで、README の「The outside program's folder」の手順で新しい鍵を入れます）。メールは消さないでください。",
    ),
    // For each reason (`no_model::Why`) what was found and what to do, both without a full stop.
    e(
        "no_model_found_unset",
        "KUREHA_DESK が設定されていますが、KUREHA_DESK_DIR がありません",
    ),
    e(
        "no_model_todo_unset",
        "調べもの係のフォルダを、/ から始まるパスで KUREHA_DESK_DIR に書いてください",
    ),
    e(
        "no_model_found_not_a_path",
        "KUREHA_DESK_DIR をフォルダのパスとして使えません",
    ),
    e(
        "no_model_todo_not_a_path",
        "/ から始まるパスを、改行などの制御文字を入れずに書いてください",
    ),
    e(
        "no_model_found_not_there",
        "KUREHA_DESK_DIR に書いた場所に、フォルダがありません",
    ),
    e(
        "no_model_todo_not_there",
        "そこに調べもの係のフォルダを作るか、KUREHA_DESK_DIR を正しいパスに直してください",
    ),
    e(
        "no_model_found_too_wide",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に書いたフォルダか、KUREHA_CALENDAR に書いたファイルのフォルダが、ホームフォルダやモデルのコマンドなど、守るとモデルが動けなくなるものを含んでいます",
    ),
    e(
        "no_model_todo_too_wide",
        "kureha を止め、KUREHA_MAIL_DIR はメールだけのフォルダに、KUREHA_DESK_DIR は調べもの係だけのフォルダに直してください。KUREHA_CALENDAR のファイルは、予定だけの専用のフォルダに移し、そのファイルの場所を書いてください",
    ),
    e(
        "no_model_found_too_wide_recorded",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に今か前に書いたフォルダか、KUREHA_CALENDAR に今か前に書いたファイルのフォルダが、ホームフォルダやモデルのコマンドなど、守るとモデルが動けなくなるものを含んでいます",
    ),
    e(
        "no_model_todo_too_wide_recorded",
        "このフォルダは kureha の記録にあるので、設定を変えても直りません。含まれているものを外へ移すか、パスの途中のリンクやマウントを元に戻すか外してください。どのフォルダかは kureha のログにあります。間違って記録したフォルダなら、kureha を動かしているコンピュータの端末で kureha folders を実行してください。記録から外す方法が出ます",
    ),
    e(
        "no_model_found_within",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に書いたフォルダか、KUREHA_CALENDAR に書いたファイルのフォルダが、システムのフォルダか、モデルの子プロセスの作業フォルダの中にあります",
    ),
    e(
        "no_model_todo_within",
        "kureha を止め、ほかの場所に作った専用のフォルダに中身を移し、その場所を設定に書いてください。KUREHA_CALENDAR のファイルは、予定だけの専用のフォルダに移し、そのファイルの場所を書いてください",
    ),
    e(
        "no_model_found_within_recorded",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に今か前に書いたフォルダか、KUREHA_CALENDAR に今か前に書いたファイルのフォルダが、システムのフォルダか、モデルの子プロセスの作業フォルダの中にあります",
    ),
    e(
        "no_model_todo_within_recorded",
        "このフォルダは kureha の記録にあるので、設定を変えても直りません。パスの途中のリンクやマウントを元に戻すか外してください。どのフォルダかは kureha のログにあります。間違って記録したフォルダなら、kureha を動かしているコンピュータの端末で kureha folders を実行してください。記録から外す方法が出ます",
    ),
    e(
        "no_model_found_name",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に書いたフォルダか、KUREHA_CALENDAR に書いたファイルのフォルダの名前に、確かに守れない文字（日本語など英数字でない文字か、\" \\ [ ] ^ のどれか）があります",
    ),
    e(
        "no_model_todo_name",
        "kureha を止め、フォルダの名前を英数字に変え、設定のパスも直してください",
    ),
    e(
        "no_model_found_name_recorded",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に今か前に書いたフォルダか、KUREHA_CALENDAR に今か前に書いたファイルのフォルダの名前に、確かに守れない文字（日本語など英数字でない文字か、\" \\ [ ] ^ のどれか）があります",
    ),
    e(
        "no_model_todo_name_recorded",
        "このフォルダは kureha の記録にあるので、設定を変えても直りません。パスの途中のリンクを元に戻すか外してください。どのフォルダかは kureha のログにあります。間違って記録したフォルダなら、kureha を動かしているコンピュータの端末で kureha folders を実行してください。記録から外す方法が出ます",
    ),
    e(
        "no_model_found_unlisted",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に今か前に書いたフォルダか、KUREHA_CALENDAR に今か前に書いたファイルのフォルダの中を確かめられません",
    ),
    e(
        "no_model_todo_unlisted",
        "フォルダとその中を、kureha を動かしているユーザーが開けるようにしてください",
    ),
    e(
        "no_model_found_second_name",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に今か前に書いたフォルダか、KUREHA_CALENDAR に今か前に書いたファイルのフォルダのファイルに、フォルダの外にも名前（ハードリンク）があり、そこから読めてしまいます",
    ),
    e("no_model_todo_second_name", "外の名前を消してください"),
    e(
        "no_model_found_opened",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に今か前に書いたフォルダか、KUREHA_CALENDAR に今か前に書いたファイルのフォルダを、隔離した試しの子プロセスが開けました",
    ),
    e(
        "no_model_todo_opened",
        "フォルダが別の場所からも見えていないか（マウントや共有）を確かめてください",
    ),
    e(
        "no_model_found_unproven",
        "KUREHA_DESK_DIR か KUREHA_MAIL_DIR に今か前に書いたフォルダか、KUREHA_CALENDAR に今か前に書いたファイルのフォルダをモデルから守れるか、確かめられませんでした",
    ),
    e(
        "no_model_todo_unproven",
        "kureha のログにある理由を見て、フォルダのあるディスクが応答するか確かめてください",
    ),
    // The DMs of drafts and approvals (`approval.rs`), and the answers to their presses.
    e(
        "approval_head",
        "返信の下書きです。内容を確かめて、承認してください（承認しても、まだ何も送られません）。",
    ),
    e(
        "approval_cannot_show",
        "本文をここでは正しく表示できないため、載せていません。「画面で直して承認」から、画面で読んで承認してください。",
    ),
    e(
        "approval_hidden",
        "見えない文字か、並びを変える文字が含まれているため、ここでは承認できません。「画面で直して承認」から、その文字がどこにあるかを確かめてください。",
    ),
    e(
        "approval_unmarked",
        "見えない文字か、並びを変える文字が含まれていて、その場所が表示されていなかったため、承認しませんでした。「画面で直して承認」から画面を開き直して、確かめてください。",
    ),
    e(
        "approval_hidden_left",
        "本文に、見えない文字か、並びを変える文字（{codes}）が残っているため、承認しませんでした。",
    ),
    e(
        "approval_look_again",
        "直した本文に、見えない文字（{codes}）があります。印の場所を確かめて、よければもう一度「この内容で承認」を押してください。まだ承認していません。",
    ),
    e(
        "approval_hidden_fixed",
        "件名か宛先に、見えない文字か、並びを変える文字（{codes}）があり、この画面では直せないため、承認できません。",
    ),
    e(
        "approval_taken_out",
        "承認できない文字を{n}個取り除きました（{codes}）。この操作では、何も承認していません。承認する前に、本文を読んでください。",
    ),
    e(
        "approval_none_to_take",
        "取り除く文字はありませんでした。この操作では、何も承認していません。",
    ),
    e("approval_label", "このまま承認"),
    e("approval_page_label", "画面で直して承認"),
    e(
        "approval_approved",
        "承認しました。まだ何も送っていません。",
    ),
    e("approval_already", "この操作はもう受け付けています。"),
    e(
        "approval_changed",
        "この下書きは表示した後に変わったため、承認しませんでした。新しい表示から承認してください。",
    ),
    e(
        "approval_newer_source",
        "元のメールが新しくなったため、この下書きは承認できません。",
    ),
    e(
        "approval_gone",
        "この下書きは、もう承認待ちではありません。",
    ),
    e(
        "approval_not_written",
        "記録に書けなかったため、承認していません。",
    ),
    e("approval_empty", "本文が空のため、承認していません。"),
    e(
        "approval_link",
        "承認の画面です（1度だけ、この端末の中でだけ開けます）：",
    ),
    e(
        "approval_link_forwarded",
        "承認の画面です（1度だけ開けます。kureha が動いている端末か、そこへ SSH 転送をつないだ端末で開けます）：",
    ),
    e("approval_no_page", "承認の画面を開けません。"),
    // The permission to ask an AI outside in a talk (`gate/talk_permission.rs`): its bounds, on the page
    // and in the terminal too, and what is said of it.
    e("talk_state", "🔵 許可について ・ 外に聞く"),
    e("talk_state_given", "🟢 許可されています ・ 外に聞く"),
    e(
        "talk_title_given",
        "外の AI に聞くことを、画面で許可しました",
    ),
    e("talk_last_day", "最後の日：{day}（この日の終わりまで）"),
    e("talk_each", "1回の質問：{minutes}分、{cost}"),
    e("talk_month", "1か月：{cost}"),
    e("talk_chars", "1回に渡す文字数：{n}文字まで"),
    e("talk_desk", "調べもの係：{desk}（{folder}）"),
    e(
        "talk_amounts",
        "金額は、新しい質問を始めてよいかを決めるためのものです。始めた質問は1回の金額を超えることがあり、そのぶん、1か月の金額も超えることがあります。",
    ),
    e(
        "talk_not_used",
        "いまの kureha には、この許可を使う機能がまだありません。この許可では、何も外に出ません。使えるようになるときは、もう一度許可をお願いします。",
    ),
    e(
        "talk_withdraw",
        "覚えのない許可のときや、終わらせるときは、「外に聞かない」と送ってください。",
    ),
    e(
        "talk_link_title",
        "外に聞く許可の画面です。押すまで、何も許可しません",
    ),
    e(
        "talk_no_offer",
        "許可を待っている申し出はありません。kureha が動いている端末で `kureha talk offer` を実行してから、もう一度送ってください。",
    ),
    e(
        "talk_no_page",
        "許可の画面を開けないため、リンクを出せません。何も許可していません。",
    ),
    e(
        "talk_unread",
        "記録を読めなかったため、リンクを出せません。何も許可していません。",
    ),
    e(
        "talk_ended",
        "外に聞く許可を終わらせました。もう一度使うには、新しい許可が要ります。",
    ),
    e(
        "talk_offer_ended",
        "許可を待っていた申し出を取り消しました。有効な許可はありません。",
    ),
    e(
        "talk_none_to_end",
        "終わらせる許可はありません。外に聞く許可は、いま有効ではありません。",
    ),
    e(
        "talk_not_ended",
        "記録に書けなかったため、外に聞く許可を終わらせていません。kureha が動いている端末で `kureha talk end` を実行してください。",
    ),
    // The DMs of the send gate (`gate.rs`), and the answers to their presses.
    e(
        "send_offer",
        "承認済みの返信を送信にできます。「送る」を押すと番号を付け、5分待ってから送信として記録します（その間は取り消せます）。今の kureha は記録するだけで、実際には誰にも送りません。",
    ),
    e("send_offer_refused", "この返信は送信にできません: "),
    e("send_label", "送る"),
    e("send_cancel_label", "取り消す"),
    e(
        "send_queued",
        "送信 #{n} を受け付けました。5分後（{at} 以降）に送信として記録します（実際には送りません）。それまでは「取り消す」で止められます。",
    ),
    e(
        "send_already",
        "この承認の送信は、もう受け付けています（#{n}）。",
    ),
    e("send_closed", "止めている間は、送信を受け付けません。"),
    e(
        "send_stopped_press",
        "止める操作があったため、受け付けていません。記録も送信もしていません。送るには、もう一度ボタンを押してください。",
    ),
    e(
        "send_not_live",
        "承認がもう有効ではありません（下書きか元のメールが変わりました）。",
    ),
    e(
        "send_new_recipient",
        "元のやり取りにいない宛先が含まれています。",
    ),
    e("send_attachment", "添付があります。"),
    e("send_link", "リンクが含まれています。"),
    e("send_operation", "返信以外の送信は、まだ扱えません。"),
    e("send_check", "検査が止めました。"),
    e(
        "send_warning",
        "この返信には検査の警告があります。内容を確かめてから決めてください。",
    ),
    e(
        "send_warning_how",
        "「警告を承知で送る」を押すと番号を付け、5分待ってから送信として記録します（その間は取り消せます）。今の kureha は記録するだけで、実際には誰にも送りません。",
    ),
    e("send_anyway_label", "警告を承知で送る"),
    e(
        "send_too_many",
        "検査の警告が多く、ここに表示しきれないため、送信にできません。",
    ),
    e(
        "send_cancelled",
        "送信 #{n} を取り消しました。記録も送信もしていません。",
    ),
    e(
        "send_cancel_sent",
        "送信 #{n} はもう送信として記録しました（実際には誰にも送っていません）。取り消せません。",
    ),
    e(
        "send_cancel_unknown",
        "送信 #{n} は、記録できたかどうか分かりません。取り消せません。",
    ),
    e(
        "send_cancel_already",
        "送信 #{n} はもう取り消されています。",
    ),
    e("send_cancel_none", "その送信は見つかりません。"),
    e(
        "send_not_written",
        "記録に書けなかったため、受け付けていません。",
    ),
    e(
        "send_told_unknown",
        "送信 #{n} は、送信として記録できたかどうか分かりません。kureha はこれをやり直しません。今の kureha は実際には送らないため、相手には何も届いていません。`kureha sends` に載っていなければ、記録されていません。",
    ),
    e(
        "send_told_stopped",
        "送信 #{n} は、止める操作があったため取り消しました。記録も送信もしていません。",
    ),
    e(
        "send_told_refused",
        "送信 #{n} は取り消しました: {why} 記録も送信もしていません。",
    ),
    // Why no draft could be made (`draft.rs`).
    e(
        "draft_no_source",
        "案件 {n} には、返信の下書きに使えるメールがありません。",
    ),
    e(
        "draft_expired",
        "案件 {n} の元のメールは本文の保存期間が過ぎたため、下書きを作れません。",
    ),
    e("draft_model", "下書きを作るモデルが答えませんでした。"),
    e(
        "draft_unreadable",
        "モデルの答えが下書きの形式に合わなかったため、使いませんでした。",
    ),
    e(
        "draft_method_forgotten",
        "使った書き方が削除されたため、この下書きは使いませんでした。もう一度書き直します。",
    ),
    e(
        "draft_source_forgotten",
        "もとのメールが削除されたため、この下書きは使いませんでした。",
    ),
    e("draft_store", "下書きを記録に書けませんでした。"),
    // The partner's notices (`notice.rs`), and the answers to their presses.
    e("notice_useful_label", "役に立った"),
    e("notice_unneeded_label", "不要だった"),
    e("notice_recorded", "記録しました。"),
    e("notice_already", "この通知への答えは、すでに記録済みです。"),
    e(
        "notice_failed",
        "記録できませんでした。もう一度押してください。",
    ),
    e("notice_unknown", "この通知のボタンはもう使えません。"),
    // What a sheet (`layout/sheet.rs`) adds to the sentences above: its state line and labels.
    e("sheet_none", "（なし）"),
    e("sheet_to", "**宛先** {to}"),
    e("sheet_subject", "**件名** {subject}"),
    e("sheet_body", "**本文**"),
    e("sheet_draft", "🔵 承認待ち ・ AI が書いた返信の下書き"),
    e("sheet_draft_footer", "承認しても、まだ何も送られません。"),
    e("sheet_offer", "🔵 判断待ち ・ 承認済みの返信"),
    e("sheet_offer_title", "この返信を送信にしますか？"),
    e("sheet_warning", "🟠 検査の警告あり ・ 承認済みの返信"),
    e("sheet_warning_title", "検査の警告があります"),
    e("sheet_refused", "🟠 送信できません ・ 承認済みの返信"),
    e("sheet_refused_title", "この返信は送信にできません"),
    e("sheet_findings", "**検査が見つけたこと**"),
    e("sheet_check", "・検査「{check}」"),
    e("sheet_queued", "🟡 受付済み ・ 送信 #{n}"),
    e("sheet_cancelled", "⚪ 取り消し済み ・ 送信 #{n}"),
    e("sheet_unknown", "🟠 結果不明 ・ 送信 #{n}"),
    e("sheet_sent", "⚪ 記録済み ・ 送信 #{n}"),
    e("sheet_not_sent", "🟠 送信を受け付けていません"),
    e("sheet_not_cancelled", "🟠 取り消していません"),
    e("sheet_approved", "🟢 承認済み"),
    e("sheet_not_approved", "🟠 承認していません"),
    e("sheet_page", "🔵 承認の画面"),
    e("sheet_no_page", "🟠 画面を開けません"),
    e("sheet_dismissed", "⚪ 返信不要"),
    e("sheet_not_dismissed", "🟠 返信不要にしていません"),
    e("sheet_no_draft", "🟠 下書きなし"),
    e("sheet_no_draft_title", "下書きを作れませんでした"),
    e("sheet_partner", "🟣 AI の言葉（確かめていません）"),
    e("sheet_partner_more", "ほか {n} 件"),
    e(
        "sheet_partner_answered",
        "この知らせへの答えを受け取りました。",
    ),
    e("sheet_answered", "🟢 記録済み"),
    e("sheet_not_answered", "🟠 記録していません"),
    // kureha#359: what the person asked to be told of.
    e("remind_kept", "🔵 覚えました ・ お知らせ"),
    e("remind_kept_at", "{at} にお知らせします"),
    e(
        "remind_kept_where",
        "この DM で、あなただけにお知らせします。",
    ),
    e("remind_cancel_label", "取り消す"),
    e("remind_ask", "🟡 確かめてください ・ お知らせ"),
    e("remind_ask_one", "この日時にお知らせしますか？"),
    e("remind_ask_many", "いつお知らせしますか？"),
    e(
        "remind_ask_past",
        "{at} は、もう過ぎています。次の日時にしますか？",
    ),
    e(
        "remind_ask_means",
        "まだ覚えていません。ボタンを押すと覚えて、この DM で、あなただけにお知らせします。",
    ),
    // kureha#373: the AI read the request.
    e(
        "remind_ask_ai_means",
        "AI が読み取った内容です。日時や言葉が違うことがあります。まだ覚えていません。ボタンを押すと覚えて、この DM で、あなただけにお知らせします。違うときは「やめる」を押して、そのまま話しかけてください。",
    ),
    e(
        "remind_not_yet",
        "⚪ お知らせは、まだ覚えていません。いつ、何をお知らせするか、そのまま話しかけてください。",
    ),
    e("remind_maybe", "⚪ お知らせの頼みでしたか？"),
    e("remind_maybe_title", "この日時にお知らせすることもできます"),
    e(
        "remind_maybe_means",
        "まだ覚えていません。いらないときは、そのままでかまいません。",
    ),
    e("remind_time_label", "{at} に知らせる"),
    e("remind_no_label", "やめる"),
    e("remind_open", "🟡 まだ覚えていません ・ お知らせ"),
    e("remind_no_words", "何をお知らせしますか？"),
    e("remind_send", "内容と日時をいっしょに送ってください。"),
    e(
        "remind_no_date",
        "その日付はありません。内容と日時をいっしょに送ってください。",
    ),
    e("remind_example", "例：金曜の夕方に、振り込みのこと言って"),
    e("remind_unread", "⚪ 覚えていません ・ お知らせ"),
    e(
        "remind_unread_title",
        "このメッセージからは、お知らせを覚えていません",
    ),
    e(
        "remind_unread_how",
        "お知らせがほしいときは、内容と日時を1行で送ってください。",
    ),
    e("remind_there", "🔵 覚えています ・ お知らせ"),
    e("remind_there_at", "同じお知らせを、もう覚えています：{at}"),
    e(
        "remind_stopped",
        "🔴 覚えていません。kureha は停止していました。「再開」と送ったあとで、もう一度お願いします。",
    ),
    e("remind_unwritten", "🔴 覚えられませんでした ・ お知らせ"),
    e("remind_unwritten_title", "お知らせを記録できませんでした"),
    e(
        "remind_unwritten_how",
        "もう一度送ってください。詳細は kureha のログにあります。",
    ),
    e("remind_due", "🔔 お知らせの時刻です"),
    e("remind_due_late", "🔔 遅れてのお知らせです"),
    e("remind_due_open", "🔔 まだ済んでいないお知らせです"),
    e("remind_due_for", "{asked}に頼まれた、{at} のお知らせです。"),
    e("remind_due_missed", "その時刻にお届けできませんでした。"),
    e("remind_took", "🔵 覚えました：{at}"),
    e("remind_took_before", "🔵 もう覚えています：{at}"),
    e(
        "remind_past",
        "🟡 この時刻はもう過ぎています。覚えていません。",
    ),
    e(
        "remind_old",
        "🟡 この確認は古くなりました（24時間）。覚えていません。",
    ),
    e(
        "remind_declined",
        "⚪ 覚えていません。この確認は終わりにしました。",
    ),
    e(
        "remind_cancelled",
        "⚪ 取り消しました。{at} のお知らせはしません。",
    ),
    e(
        "remind_cancelled_before",
        "⚪ このお知らせは、もう取り消してあります。",
    ),
    e(
        "remind_too_late",
        "⚪ このお知らせは、もう時刻になりました。取り消せません。",
    ),
    e(
        "remind_unknown",
        "⚪ このボタンのお知らせは、kureha の記録にありません。",
    ),
    e(
        "remind_press_unwritten",
        "🔴 記録に書けなかったため、何も変えていません。詳細は kureha のログにあります。",
    ),
    // kureha#375: a told one is marked done or put off.
    e("remind_done_label", "済んだ"),
    e("remind_later_hour_label", "あとで：1時間後"),
    e("remind_later_evening_label", "あとで：今日の夕方 {at}"),
    e("remind_later_morning_label", "あとで：明日の朝 {at}"),
    e(
        "remind_done",
        "⚪ 済みにしました。朝の一覧にも、もう出しません。",
    ),
    e("remind_done_before", "⚪ もう済みにしてあります。"),
    e("remind_later", "🔵 {at} に、もう一度お知らせします。"),
    e(
        "remind_evening_over",
        "🟡 今日の夕方（{at}）は、もう過ぎています。何も変えていません。ほかの時間を選んでください。",
    ),
    e(
        "remind_taken_before",
        "⚪ この操作は、もう受け取っています。",
    ),
    e(
        "remind_failing",
        "🔴 頼まれていたお知らせを、いまお届けできません。kureha の記録を読み書きできないためです。直りしだいお届けします。詳細は kureha のログにあります。",
    ),
    // kureha#379: the list of the reminders, and what is done from it.
    e("remind_list", "🔔 お知らせ {n}件"),
    e("remind_list_none", "覚えているお知らせはありません。"),
    e("remind_list_told", "{at} のお知らせ ・ まだ済んでいません"),
    e("remind_list_done_label", "{n} 済んだ"),
    e("remind_list_fix_label", "{n} 直す"),
    e("remind_list_delete_label", "{n} 消す"),
    e("remind_list_before_label", "前の5件"),
    e("remind_list_after_label", "次の5件"),
    // kureha#493: the deletions that a put-back cut off from their button, in the same list.
    e("remind_list_gone", "⚪ 消したお知らせ {n}件"),
    e(
        "remind_list_both",
        "🔔 お知らせ {n}件 ・ 消したもの {gone}件",
    ),
    e(
        "remind_list_deleted",
        "{at} のお知らせ ・ 消してあります（{until} まで元に戻せます）",
    ),
    e("remind_list_back_label", "{n} 元に戻す"),
    e(
        "remind_list_unread",
        "🔴 記録を読めなかったため、お知らせの一覧を出せません。詳細は kureha のログにあります。",
    ),
    e(
        "remind_deleted",
        "⚪ 消しました：{at} のお知らせ。24時間は元に戻せます。",
    ),
    e("remind_back_label", "元に戻す"),
    e(
        "remind_deleted_before",
        "⚪ このお知らせは、もう消してあります。",
    ),
    e("remind_back", "🔵 元に戻しました：{at} のお知らせ"),
    e(
        "remind_back_over",
        "🟡 24時間を過ぎたため、元に戻せません。",
    ),
    e("remind_back_used", "⚪ このボタンは、もう使えません。"),
    e("remind_fix_title", "お知らせを直す"),
    e("remind_fix_when", "いつ"),
    e("remind_fix_what", "何を"),
    e("remind_fixed", "🔵 直しました：{at} にお知らせします"),
    e("remind_fixed_words", "🔵 直しました。日時はそのままです。"),
    e(
        "remind_fixed_before",
        "⚪ この確認の日時には、もう直してあります。",
    ),
    e("remind_fix_same", "⚪ 変わったところはありません。"),
    e(
        "remind_fix_asked",
        "🟡 まだ何も変えていません。日時を確かめるカードを送ります。",
    ),
    e(
        "remind_fix_means",
        "まだ何も変えていません。日時のボタンを押すと、このお知らせに直します。",
    ),
    e(
        "remind_fix_declined",
        "⚪ 直していません。お知らせは、もとのままです。",
    ),
    e(
        "remind_fix_ended",
        "🟡 この確認は、もう使えません。これでは何も変えていません。",
    ),
    e(
        "remind_fix_past",
        "🟡 この時刻はもう過ぎています。何も変えていません。",
    ),
    e(
        "remind_fix_unread",
        "🟡 日時を読み取れなかったため、何も変えていません。「1月5日9:00」や「金曜の夕方」のように書いてください。",
    ),
    e(
        "remind_fix_no_date",
        "🟡 その日付はないため、何も変えていません。",
    ),
    e(
        "remind_fix_no_words",
        "🟡 お知らせする言葉がないため、何も変えていません。",
    ),
    e(
        "remind_fix_long",
        "🟡 お知らせする言葉が300文字を超えているため、何も変えていません。",
    ),
    e(
        "remind_fix_lines",
        "🟡 お知らせする言葉が2行以上あるため、何も変えていません。1行にしてください。",
    ),
    e(
        "remind_fix_hidden",
        "🟡 お知らせする言葉に見えない文字があるため、何も変えていません。",
    ),
    e(
        "remind_fix_digits",
        "🟡 数字だけの言葉は PIN かもしれないため、何も変えていません。",
    ),
    e(
        "remind_fix_gone",
        "⚪ この入力欄は、もう使えません。何も変えていません。一覧の「直す」からやり直してください。",
    ),
    e(
        "remind_fix_unopened",
        "🔴 入力欄を開けませんでした。もう一度「直す」を押してください。詳細は kureha のログにあります。",
    ),
    e(
        "remind_fix_stopped",
        "🔴 直していません。kureha は停止していました。「再開」と送ったあとで、もう一度お願いします。",
    ),
    e("request_title", "頼みごと {id}"),
    e("request_open", "🟡 まだ渡していません"),
    e("request_calling", "🟠 渡しています"),
    e("request_held", "🟢 {who} が預かりました（{at}）"),
    e(
        "request_late",
        "🟠 {who} が預かりました ・ まだ担当に渡っていません（{at}）",
    ),
    e("request_taken", "🟢 {who} の担当に渡りました（{at}）"),
    e("request_answered", "🟢 {who} から返事が来ました（{at}）"),
    e(
        "request_refused",
        "↩️ {who} が受け取りませんでした ・ 文は渡っていません。",
    ),
    e("request_unknown", "❓ 届いたか分かりません"),
    e("request_dismissed", "⚪ やめました ・ 何も渡していません。"),
    e(
        "request_stopped",
        "⚪ 停止したので、やめました ・ 何も渡していません。頼むときは、もう一度書いてください。",
    ),
    e(
        "request_off",
        "⚪ 受け渡しが切られたので、やめました ・ 何も渡していません。",
    ),
    e(
        "request_not_started",
        "↩️ 渡せませんでした ・ {who} を動かせませんでした。文はどこにも渡っていません。頼むときは、もう一度書いてください。",
    ),
    e(
        "request_ended_erased",
        "⚪ 文を消したので、やめました ・ 何も渡していません。頼むときは、もう一度書いてください。",
    ),
    e("request_erased", "この文は、kureha の記録から消しました。"),
    e(
        "request_erased_handed",
        "この文は、kureha の記録から消しました。{who} に届いた分は、kureha からは消せません。",
    ),
    e("request_whole", "{who} に渡す文（これがすべてです）"),
    e(
        "request_taken_out",
        "見えない文字を{n}つ取り除きました。上の文が、渡すもののすべてです。",
    ),
    e("request_for_good", "渡すと取り消せません。{then}"),
    e(
        "request_no_approval",
        "これは頼みごとです。承認にも、{who} の質問への答えにもなりません。",
    ),
    e("request_take_label", "この内容で頼む"),
    e("request_no_label", "やめる"),
    e(
        "request_unknown_means",
        "{who} の返事が途中で切れました。届いているかもしれません。二重にしないため、kureha からは渡し直しません。{look}",
    ),
    e(
        "request_unknown_again",
        "{who} の返事が途中で切れました。届いているかもしれません。下のボタンで、同じ頼みごとをもう一度渡せます。前の分が届いていれば、{who} は1件として扱うので、二重にはなりません。1日の回数には数えます。",
    ),
    e("request_again_label", "同じ頼みごとをもう一度渡す"),
    e(
        "request_again_not",
        "渡し直していません。前に渡した分が届いたかは、まだ分かりません。{look}",
    ),
    e(
        "request_again_refused",
        "{who} は、渡し直した分を受け取りませんでした。前に渡した分が届いたかは、まだ分かりません。",
    ),
    e(
        "request_again_old",
        "このボタンは、もう押されています。いちばん新しいお知らせのボタンを使ってください。",
    ),
    e(
        "request_again_full",
        "{who} へ渡す操作は1日{n}回までで、きょうの分を使い切りました。渡し直していません。前に渡した分が届いたかは、まだ分かりません。あした以降に、もう一度このボタンを押してください。",
    ),
    e(
        "request_again_erased",
        "この頼みごとの文は、kureha の記録から消したので、渡し直せません。前に渡した分が届いたかは、まだ分かりません。{look}",
    ),
    e(
        "request_look_card",
        "カードにある渡し先で、届いているか確かめてください。",
    ),
    e(
        "request_short_layout",
        "頼みごと {id}：この形では全部を見せられないため、渡せません。何も渡していません。",
    ),
    e(
        "request_short_calling",
        "頼みごと {id}：{who} に渡しています。",
    ),
    e(
        "request_short_held",
        "頼みごと {id}：{who} が預かりました。",
    ),
    e(
        "request_short_refused",
        "頼みごと {id}：{who} が受け取りませんでした。文は渡っていません。",
    ),
    e(
        "request_short_unknown",
        "頼みごと {id}：届いたか分かりません。{look}",
    ),
    e(
        "request_short_dismissed",
        "頼みごと {id}：やめました。何も渡していません。",
    ),
    e(
        "request_too_long",
        "長すぎて全部を見せられません（{n}文字）。切って渡すことはしません。2つに分けてもらえれば渡せます。",
    ),
    e(
        "request_fence",
        "「```」が入っていると、そのままの形で見せられません。",
    ),
    e(
        "request_empty",
        "頼みたいことが書かれていません。添付ファイルは読めません。",
    ),
    e(
        "request_pin",
        "6桁以上の数字だけの文は PIN かもしれないので、扱いません。記録もしていません。",
    ),
    e(
        "request_unwritten",
        "記録に書けなかったため、カードを作れませんでした。",
    ),
    e(
        "request_no_card",
        "⚪ 頼みごとのカードは、まだありません。何も渡していません。カードを出すには、「{word}：」に続けて、頼みたいことを書いてください。",
    ),
    e(
        "request_no_receiver",
        "DM からの頼みごとは、いま切れています。この文は、どこにも渡していません。理由は、kureha の起動時のログにあります。",
    ),
    e("request_not_now", "いまは渡せません。何も渡していません。"),
    e(
        "request_day_full",
        "{who} へ渡す操作は1日{n}回までで、きょうの分を使い切りました。この頼みごとは渡していません。あした以降に、もう一度このボタンを押してください。",
    ),
    e("request_already", "この頼みごとは、もう押されています。"),
    e(
        "request_unread",
        "頼みごと {id} が渡されたかどうか、いまは分かりません。kureha の記録で確かめられないためです。カードに「まだ渡していません」とあっても、もう届いているかもしれません。もう一度頼む前に、{look}",
    ),
    e(
        "request_old",
        "このボタンはもう使えません。頼みごと {id} のいまの状態は、いちばん新しいカードにあります。",
    ),
    // The card of a look-up (`gate/job_card.rs`, `layout/look_up.rs`). Its numbers are the row's.
    e("look_up_title", "調べもの #{id}"),
    e("look_up_whole", "渡す文（これがすべてです）"),
    e(
        "look_up_limits",
        "上限の目安：{minutes}分、{cost}（設定した値）。質問が来ても、いまは答えられず、{hours}時間で終わります。",
    ),
    e(
        "look_up_for_good",
        "渡した文は、外の調べもの係、そのモデル提供元、検索先に届き、取り戻せません。検索先のサイトに文の一部が伝わることもあります。",
    ),
    e(
        "look_up_care",
        "メールの文や人の名前が入っていないか見てください。",
    ),
    e(
        "look_up_month_full",
        "今月の残りに、この調べものの上限が入らないため、いまは渡せません。今月の合計は {sum}、設定した月の上限は {month} です（費用が決まっていない調べものは、少なくとも上限の額で数えます）。",
    ),
    e(
        "look_up_month_too_large",
        "今月の合計が大きすぎて計算できないため、いまは渡せません。",
    ),
    e("look_up_take_label", "この内容で渡す"),
    e("look_up_no_label", "やめる"),
    e("look_up_cancel_label", "中止"),
    e("look_up_open", "🟡 まだ渡していません"),
    e("look_up_calling", "🟠 渡しています"),
    e("look_up_taken", "🟢 渡しました"),
    e("look_up_waiting", "🟢 渡しました ・ 順番待ちです。"),
    e("look_up_working", "🟢 渡しました ・ 調べています。"),
    e(
        "look_up_question",
        "❓ 質問が来ています ・ いまの kureha からは答えられません。答えがないまま{hours}時間たつと、調べもの係が終わらせます。",
    ),
    e(
        "look_up_done",
        "🟢 ページが返ってきました ・ 別のメッセージで送りました。",
    ),
    e(
        "look_up_done_untold",
        "🟢 ページが返ってきました ・ まだ送り終えていません。停止中なら、再開のあとに送ります。",
    ),
    e("look_up_no_page", "⚪ ページはありません ・ {why}"),
    // Why a job ended without a page: on the card and in the message of its end.
    e(
        "look_up_end_time",
        "時間の上限に達したため、途中で終わりました。",
    ),
    e(
        "look_up_end_cost",
        "費用の上限に達したため、途中で終わりました。",
    ),
    e(
        "look_up_end_provider_limit",
        "調べもの係が使うモデル提供元の、利用額の上限に達したため、途中で終わりました。",
    ),
    e(
        "look_up_end_interrupted",
        "調べもの係が途中で止まったため、終わりました。",
    ),
    e(
        "look_up_end_no_answer",
        "調べもの係の質問に答えがないまま、待つ時間が過ぎたため、終わりました。",
    ),
    e(
        "look_up_end_error",
        "調べもの係の中でエラーが起きたため、終わりました。",
    ),
    e(
        "look_up_end_gone",
        "調べもの係に、この調べものの記録がもうありません。どうなったかは分かりません。",
    ),
    e(
        "look_up_end_cancelled",
        "調べもの係の側で、中止されたか消されました。",
    ),
    // What it cost, on the card and in the message of its end, and what the month came to.
    e("look_up_cost", "費用：{cost}（調べもの係の計算）"),
    e(
        "look_up_cost_open",
        "費用：まだ分かりません（いまのところ {cost}）。分かったら、ここに書きます。",
    ),
    e(
        "look_up_cost_open_told",
        "費用：まだ分かりません（いまのところ {cost}）。分かったら、調べもののカードに書きます。",
    ),
    e(
        "look_up_cost_passed",
        "この費用が決まったとき、今月の調べものは {sum} / {month} で、月の上限を超えていました。",
    ),
    e("look_up_used", "今月の調べもの：{sum} / {month}{open}"),
    e(
        "look_up_used_alone",
        "今月の調べもの：{sum}{open}。月の上限は表示できません（月の上限か通貨の設定が、ないか、読めないか、この調べものの通貨と違います）。",
    ),
    e(
        "look_up_used_open",
        "（費用が決まっていない調べものは、少なくとも上限の額で数えます）",
    ),
    e(
        "look_up_used_unread",
        "今月の合計は、記録に読めないところがあるため計算できません。",
    ),
    e(
        "look_up_used_passed",
        "今月の上限を超えているため、いまは新しい調べものを渡しません。来月になるか、KUREHA_DESK_MONTH_COST を上げて kureha を起動し直すと、また渡せます。",
    ),
    // The message above the page, and the one of an end without a page (`gate/job_page.rs`).
    e(
        "look_up_page_came",
        "🟢 調べもの #{id} のページが返ってきました",
    ),
    e(
        "look_up_page_care",
        "外の調べもの係が書いたものです。使う前に確かめてください。",
    ),
    e("look_up_page_cut", "長いため、途中までです。"),
    e("look_up_page_empty", "ページの中身は空でした。"),
    e(
        "look_up_ended",
        "⚪ 調べもの #{id} は、ページがないまま終わりました",
    ),
    e(
        "look_up_ended_again",
        "kureha がもう一度渡すことはありません。{again}",
    ),
    e(
        "look_up_again_on",
        "もう一度頼むときは、「調べて：」をつけて送ってください。",
    ),
    e(
        "look_up_again_off",
        "いまは調べものを使えません。設定を直して kureha を起動し直してから、「調べて：」をつけて送ってください。",
    ),
    e(
        "look_up_again_unset",
        "いまは調べものが切られています。KUREHA_DESK を設定して kureha を起動し直してから、「調べて：」をつけて送ってください。それまでに送った文は、調べものではなく、いつもの会話として読みます。",
    ),
    e(
        "look_up_missing",
        "⚪ 中止しました ・ 届いていましたが、確かめられなかったので中止しました。文は外に渡っています。",
    ),
    e("look_up_unknown", "❓ 届いたか確かめています"),
    e(
        "look_up_not_taken",
        "↩️ 届いていませんでした。もう一度頼むときは、同じ文を送ってください。",
    ),
    e("look_up_dismissed", "⚪ やめました ・ 何も渡していません。"),
    e(
        "look_up_refused_limit",
        "↩️ 受け付けられませんでした ・ 上限が調べもの係の上限を超えているか、通貨が係のものと違います。{rest} もう一度頼むときは、同じ文を送ってください。",
    ),
    e(
        "look_up_refused_desk",
        "↩️ 受け付けられませんでした ・ 調べもの係が、カードを作ったときと別のものか、別の場所に移っています。{rest} もう一度頼むときは、同じ文を送ってください。",
    ),
    e(
        "look_up_refused_busy",
        "↩️ 受け付けられませんでした ・ 調べもの係が、ほかの調べものをしています。{rest} もう一度頼むときは、終わってから同じ文を送ってください。",
    ),
    e(
        "look_up_refused",
        "↩️ 受け付けられませんでした ・ {rest} もう一度頼むときは、同じ文を送ってください。",
    ),
    e(
        "look_up_refused_rest",
        "調べものは始まっていません。文は調べもの係のプログラムに届いたかもしれませんが、係は受け付けず、残していません。",
    ),
    // After the person's `中止`.
    e(
        "look_up_cancelling",
        "🟠 中止しています ・ 調べもの係に中止を頼んでいます。答えがあるまで、くり返します。",
    ),
    e(
        "look_up_cancelled",
        "⚪ 中止しました ・ ページは送りません。",
    ),
    e(
        "look_up_withheld",
        "⚪ 中止しました ・ 返ってきたページは、もう送りません。送り始めていた分は、届いているか、このあと届くことがあります。",
    ),
    e("look_up_cancelled_not_taken", "⚪ 中止しました ・ {rest}"),
    e(
        "look_up_cancel_for_good",
        "それまでに使った費用と、外に渡した文は、取り戻せません。",
    ),
    // In the reply to a stop that ends one, and in the reply to the resume after it.
    e(
        "look_up_stop_ends",
        "外に頼んだ調べもの{n}件の中止を、調べもの係に頼みます。使った費用と、外に渡した文は、取り戻せません。",
    ),
    e(
        "look_up_stop_unsaved",
        "ただし、記録できていません。記録できる前に kureha が終わると、調べものが続き、ページが届くことがあります。",
    ),
    e(
        "look_up_resumed_ended",
        "調べもの #{id}：停止で中止しました。ページは送りません。",
    ),
    e(
        "look_up_resumed_not_taken",
        "調べもの #{id}：停止で中止しました。調べものは始まっていません。",
    ),
    e(
        "look_up_resumed_asking",
        "調べもの #{id}：停止で中止を頼みました。調べもの係の答えがまだないので、答えがあるまでくり返します。",
    ),
    e(
        "look_up_resumed_unwritten",
        "調べもの #{id}：停止で中止し、調べもの係は終わったと答えました。kureha の記録には、まだ書けていません。",
    ),
    e(
        "look_up_resumed_rest",
        "ほかに、停止で中止を頼んだ調べものが{n}件あります。",
    ),
    // The replies to the message that asks for one.
    e(
        "look_up_stopped",
        "停止したので、カードを作っていません。頼むときは、もう一度送ってください。",
    ),
    e(
        "look_up_off",
        "調べものは、いま使えません。{causes}。直して kureha を起動し直してから、もう一度送ってください。この文は、どこにも渡さず、記録もしていません。",
    ),
    e(
        "look_up_no_model",
        "調べものは、いま使えません。{found}。{todo}。直して kureha を起動し直してから、もう一度送ってください。この文は、どこにも渡さず、記録もしていません。",
    ),
    e(
        "look_up_empty",
        "調べることが書かれていません。「調べて：」のあとに書いてください。添付ファイルは読めません。",
    ),
    e(
        "look_up_pin",
        "6桁以上の数字だけの文は PIN かもしれないので、扱いません。記録もしていません。",
    ),
    e(
        "look_up_hidden",
        "見えない文字が {n} 個入っているため、カードを作っていません。見える文だけを渡すためです。その部分を打ち直して、もう一度送ってください。",
    ),
    e(
        "look_up_fence",
        "「```」が入っていると、そのままの形で見せられないため、カードを作っていません。",
    ),
    e(
        "look_up_too_long",
        "長すぎて全部を見せられないため、カードを作っていません（{n}文字）。切って渡すことはしません。短くするか、2つに分けて送ってください。",
    ),
    e(
        "look_up_no_answer",
        "調べもの係が答えないか、答えを読めないため、カードを作っていません。何も渡していません。",
    ),
    e(
        "look_up_above",
        "設定が調べもの係の上限を超えているため、カードを作っていません。何も渡していません。",
    ),
    e(
        "look_up_above_one",
        "- {what}：{setting} は {value}、係の上限は {ceiling}",
    ),
    e(
        "look_up_above_currency",
        "- 通貨：{setting} は {value}、係の通貨は {ceiling}",
    ),
    e("look_up_what_minutes", "時間"),
    e("look_up_what_cost", "費用"),
    e("look_up_what_hours", "答えを待つ時間"),
    e("look_up_minutes", "{n}分"),
    e("look_up_hours", "{n}時間"),
    e(
        "look_up_unwritten",
        "記録に書けなかったため、カードを作れませんでした。何も渡していません。",
    ),
    // The line on the card after a press that handed nothing over, and its reasons.
    e(
        "look_up_pressed",
        "{at} に押されましたが、渡していません：{why}",
    ),
    e(
        "look_up_why_stop",
        "停止したためです。再開したあとで押せば渡せます。",
    ),
    e(
        "look_up_why_no_answer",
        "調べもの係が答えないか、答えを読めません。",
    ),
    e(
        "look_up_why_record",
        "記録に書けませんでした。もう一度押してください。",
    ),
    e(
        "look_up_why_desk",
        "調べもの係が、カードを作ったときと別のものです。頼むときは、同じ文をもう一度送ってください。",
    ),
    e(
        "look_up_why_folder",
        "調べもの係が、カードを作ったときと別の場所にあります。頼むときは、同じ文をもう一度送ってください。",
    ),
    e(
        "look_up_why_folder_not_kept",
        "調べもの係のフォルダを、モデルから守っていません。KUREHA_DESK_DIR を直して、kureha を起動し直してください。",
    ),
    e(
        "look_up_why_above",
        "{what}の上限（{value}）が、調べもの係の上限（{ceiling}）を超えています。",
    ),
    e(
        "look_up_why_desk_currency",
        "通貨が、調べもの係の通貨（{currency}）と違います。",
    ),
    e(
        "look_up_why_busy",
        "ほかの調べものが動いています。終わってから押してください。",
    ),
    e(
        "look_up_why_currency",
        "設定した通貨が {currency} に変わっています。頼むときは、同じ文をもう一度送ってください。",
    ),
    e("look_up_why_month", "今月の残りに、上限が入りません。"),
    e(
        "look_up_why_month_too_large",
        "今月の合計が大きすぎて計算できません。",
    ),
    e(
        "look_up_why_not_started",
        "調べもの係を起動できませんでした。",
    ),
    // The replies to a press.
    e(
        "look_up_press_off",
        "まだ渡していません。調べものは、いま使えません。{causes}。直して kureha を起動し直せば、このカードのボタンで渡せます。",
    ),
    e(
        "look_up_press_unset",
        "まだ渡していません。調べものは切られています（KUREHA_DESK がありません）。設定して kureha を起動し直せば、このカードのボタンで渡せます。",
    ),
    e(
        "look_up_press_no_model",
        "まだ渡していません。{found}。{todo}。直して kureha を起動し直せば、このカードのボタンで渡せます。",
    ),
    e(
        "look_up_press_old",
        "このボタンはもう使えません。いちばん新しいカードのボタンを押してください。",
    ),
    e(
        "look_up_press_already",
        "この調べものは、もう押されています。いまの状態はカードにあります。",
    ),
    e(
        "look_up_press_dismissed",
        "この調べものは、もうやめてあります。何も渡していません。",
    ),
    e(
        "look_up_press_unread",
        "記録を読めないため、この調べものの状態を確かめられません。このボタンの操作はしていません。",
    ),
    e(
        "look_up_press_not_dismissed",
        "記録に書けなかったため、やめられませんでした。もう一度押してください。",
    ),
    e(
        "look_up_press_cancelled",
        "この調べものの中止は、もう受け付けています。いまの状態はカードにあります。",
    ),
    e(
        "look_up_press_over",
        "この調べものは、もう終わっています。中止するものはありません。いまの状態はカードにあります。",
    ),
    e(
        "look_up_press_not_cancelled",
        "記録に書けなかったため、中止できませんでした。もう一度押してください。",
    ),
    e(
        "look_up_press_no_way_back",
        "渡していません。ただし、記録に書けなかったか、記録を読めないため、カードのボタンが戻らないことがあります。そのときは、カードが「届いていませんでした」に変わってから、同じ文をもう一度送ってください。",
    ),
    // The card of a decision (`gate/decision.rs`, `layout/decision.rs`). `id` is the row's.
    e("decision_draft", "🟡 まだ確認していません"),
    e("decision_confirmed", "🟢 確認済みです"),
    e(
        "decision_declined",
        "⚪ 残していません ・ 文は kureha の記録から消しました。",
    ),
    e(
        "decision_forgotten",
        "⚪ 忘れました ・ 文は kureha の記録から消しました。",
    ),
    e("decision_title", "決めごと {id}：{title}"),
    e("decision_number", "決めごと {id}"),
    e("decision_what", "**決めたこと**"),
    e("decision_why", "**理由**"),
    e("decision_no_why", "理由は書かれていません。"),
    e("decision_day", "**決めた日** {day}"),
    e("decision_until", "**いつまで** {day} まで"),
    e("decision_no_until", "**いつまで** 終わりの日はありません"),
    e("decision_words", "**探すときの言葉** {words}"),
    e("decision_no_words", "**探すときの言葉** ありません"),
    e(
        "decision_look",
        "AI が書いた下書きです。違うところがあれば「残さない」を押して、言い直してください。",
    ),
    e("decision_keep_label", "残す"),
    e("decision_drop_label", "残さない"),
    // The card that asks whether the draft takes the place of the confirmed decision `old`.
    e("decision_before", "🟢 前からある、確認済みの決めごと"),
    e(
        "decision_asks",
        "決めごと {id} は、決めごと {old} の代わりですか。",
    ),
    e(
        "decision_asks_swap",
        "- 「置き換える」：決めごと {id} を残します。決めごと {old} は、もう使いません。",
    ),
    e(
        "decision_asks_keep",
        "- 「両方残す」：決めごと {id} を残します。決めごと {old} も、そのまま使います。",
    ),
    e(
        "decision_asks_drop",
        "- 「残さない」：決めごと {id} は残しません。決めごと {old} は、そのまま使います。",
    ),
    e(
        "decision_asks_end",
        "決めごと {id} は {day} で終わります。置き換えると、そのあとも決めごと {old} には戻りません。",
    ),
    e(
        "decision_unasked",
        "決めごと {old} の代わりかもしれませんが、両方を1枚に出せないため、置き換えは選べません。「残す」を押すと、両方が残ります。",
    ),
    e("decision_swap_label", "置き換える"),
    e("decision_both_label", "両方残す"),
    e("decision_replaces", "決めごと {old} を置き換えました。"),
    e("decision_replaced", "⚪ 置き換え済み"),
    e(
        "decision_replaced_by",
        "⚪ 置き換え済み ・ 決めごと {by} に置き換えました",
    ),
    e(
        "decision_short_replaced",
        "決めごと {id}：置き換え済みです。",
    ),
    e(
        "decision_short_draft",
        "決めごと {id}：まだ確認していません。",
    ),
    e("decision_short_confirmed", "決めごと {id}：確認済みです。"),
    e(
        "decision_short_declined",
        "決めごと {id}：残していません。文は kureha の記録から消しました。",
    ),
    e(
        "decision_short_forgotten",
        "決めごと {id}：忘れました。文は kureha の記録から消しました。",
    ),
    // The DMs in place of a card, and the replies to a message and to a press.
    e(
        "decision_card_refused",
        "決めごとのカードを Discord が受け付けなかったため、確認してもらえません。何も残していません。言い方を変えて、もう一度書いてください。",
    ),
    e(
        "decision_card_left",
        "カードを書き換えられませんでした。前の文やボタンが見えたままのカードがあるかもしれません。気になるときは、Discord でそのカードを消してください。",
    ),
    e(
        "decision_stopped",
        "停止したので、決めごとは何も残していません。残すときは、もう一度書いてください。",
    ),
    e(
        "decision_empty",
        "決めたことが書かれていません。「決めた：」のあとに書いてください。何も残していません。",
    ),
    e(
        "decision_unwritten",
        "記録に書けなかったため、決めごとは何も残していません。もう一度書いてください。詳細は kureha のログにあります。",
    ),
    e(
        "decision_gone",
        "もとになる会話が記録から消されたため、決めごとは何も残していません。",
    ),
    e(
        "decision_other_gone",
        "下書きに使った決めごとが記録から消されたため、決めごとは何も残していません。もう一度書いてください。",
    ),
    e(
        "decision_failed",
        "AI が下書きを作れませんでした。決めごとは何も残していません。もう一度書いてください。詳細は kureha のログにあります。",
    ),
    e(
        "decision_unusable",
        "AI の下書きが決まった形になっていなかったため、使いませんでした。決めごとは何も残していません。もう一度書いてください。",
    ),
    e("decision_nothing_kept", "決めごとは何も残していません。"),
    e(
        "decision_old",
        "このボタンはもう使えません。決めごと {id} は、いちばん新しいカードのボタンを押してください。",
    ),
    e(
        "decision_anew",
        "カードを出したあとで決めごとの状態が変わったため、決めごと {id} のカードを作り直しました。まだ何も変えていません。カードを見て、もう一度選んでください。",
    ),
    e(
        "decision_already_kept",
        "決めごと {id} は、もう確認済みです。消すときは、kureha が動いている端末で `kureha forget --decision {id}` を実行してください。",
    ),
    e(
        "decision_already_dropped",
        "決めごと {id} は、もう「残さない」にしてあります。文は残っていません。",
    ),
    e(
        "decision_unknown",
        "この決めごとは、kureha の記録にありません。何も変えていません。",
    ),
    e(
        "decision_press_unwritten",
        "記録に書けなかったため、何も変えていません。もう一度押してください。",
    ),
    // Beneath an answer: the decisions it rests on (`gate/decision_answer.rs`).
    e("beneath_state", "決めごとの記録から"),
    e(
        "beneath_absent",
        "この質問に当てはまる決めごとは、記録から見つかりませんでした。",
    ),
    e(
        "beneath_not_said",
        "この答えが決めごとに基づくかどうかは、確かめられませんでした。AI に渡した決めごとは次のとおりです。",
    ),
    e(
        "beneath_gone",
        "この答えのもとになった決めごとの一部は、答えているあいだに記録から消えました。この答えは記録に残しません。",
    ),
    e(
        "beneath_unread",
        "記録を読み直せなかったため、AI に渡した決めごとは表示しません。",
    ),
    e("beneath_from", "決めた日 {day} ・ もと {source} ・ {state}"),
    e("beneath_dm", "{at} の DM"),
    e("beneath_no_dm", "不明"),
    e("beneath_confirmed", "🟢 確認済み"),
    e("beneath_until", "{state} ・ {day} まで"),
    e("beneath_ended", "{state} ・ ⚪ {day} で終わっています"),
    e("beneath_replaced", "⚪ 置き換え済み（いまは使いません）"),
    e(
        "beneath_replaced_now",
        "⚪ 置き換え済み（いまは決めごと {now} を使います）",
    ),
    e(
        "beneath_replaces",
        "決めごと {old}（決めた日 {day}）を置き換えました",
    ),
];

/// The table's text `name`, found while the program is built: a name that is not in the table
/// does not build.
pub(super) const fn fixed(name: &str) -> &'static str {
    const fn same(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    let mut i = 0;
    while i < TABLE.len() {
        if same(TABLE[i].name.as_bytes(), name.as_bytes()) {
            return TABLE[i].ja;
        }
        i += 1;
    }
    panic!("no text of that name")
}

/// The whole table, for tests and for anything that must walk it.
pub fn table() -> &'static [Entry] {
    TABLE
}

/// The words that stop everything, each matched as a whole message after trimming (ASCII case is
/// ignored). A later language adds its own words here, one group per language; the busy note
/// names all of them.
pub const STOP_WORDS: &[&str] = &[
    // English
    "stop",
    // Japanese: teishi, tomete, sutoppu
    "停止",
    "止めて",
    "ストップ",
];

/// Whether a message is, as a whole after trimming, one of the stop words.
pub fn is_stop_word(text: &str) -> bool {
    let text = text.trim();
    STOP_WORDS.iter().any(|w| text.eq_ignore_ascii_case(w))
}

/// The stop words as the busy note shows them: each in its own corner brackets.
pub(super) fn stop_words_quoted() -> String {
    STOP_WORDS.iter().map(|w| format!("「{w}」")).collect()
}

/// The words that open a closed gate again, each matched as a whole message after trimming
/// (ASCII case is ignored), as the stop words are. No model is asked. English `resume`, then
/// Japanese saikai.
pub const RESUME_WORDS: &[&str] = &["resume", "再開"];

/// Whether a message is, as a whole after trimming, one of the resume words.
pub fn is_resume_word(text: &str) -> bool {
    let text = text.trim();
    RESUME_WORDS.iter().any(|w| text.eq_ignore_ascii_case(w))
}

/// The resume words as the stop replies name them: 「resume」か「再開」.
pub(super) fn resume_words_quoted() -> String {
    RESUME_WORDS
        .iter()
        .map(|w| format!("「{w}」"))
        .collect::<Vec<_>>()
        .join("か")
}

/// The words that ask for a fresh link to the localhost page, each matched as a whole message
/// after trimming (ASCII case is ignored). No model is asked. English `screen`, then Japanese
/// gamen.
pub const PAGE_WORDS: &[&str] = &["screen", "画面"];

/// The words that bring the list of the reminders (kureha#379), matched as the page words are. No
/// model is asked. English `reminders`, then Japanese oshirase, which the morning list names.
pub const REMINDER_WORDS: &[&str] = &["reminders", "お知らせ"];

/// Whether a message is, as a whole after trimming, one of the words for the list of the reminders.
pub fn is_reminder_word(text: &str) -> bool {
    let text = text.trim();
    REMINDER_WORDS.iter().any(|w| text.eq_ignore_ascii_case(w))
}

/// Whether a message is, as a whole after trimming, one of the page words.
pub fn is_page_word(text: &str) -> bool {
    let text = text.trim();
    PAGE_WORDS.iter().any(|w| text.eq_ignore_ascii_case(w))
}

/// The page words as the link's text names them: 「screen」か「画面」.
pub(super) fn page_words_quoted() -> String {
    PAGE_WORDS
        .iter()
        .map(|w| format!("「{w}」"))
        .collect::<Vec<_>>()
        .join("か")
}

/// A fixed text, named. [`Text::render`] gives what the person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text {
    /// The note sent when the model is slow.
    Working,
    /// The reply to work asked for while the gate is closed.
    Closed,
    UnknownButton,
    /// The answer to a button from before an older record was put back (kureha#460).
    OldButton,
    /// The label of the stop button.
    StopLabel,
    AlreadyStopped,
    /// A stop at a closed gate while model processes of an earlier stop are still unconfirmed:
    /// how many, and their pids.
    AlreadyStoppedLeft {
        left: usize,
        pids: Vec<i32>,
    },
    Stopped {
        cancelled: usize,
        asked: usize,
    },
    StoppedLeft {
        cancelled: usize,
        asked: usize,
        left: usize,
    },
    /// Sent after the stop reply when `n` cancelled notices could not be marked dropped.
    StopDropUnsaved {
        n: usize,
    },
    /// Sent after the stop reply when the closed gate could not be written down.
    StopGateUnsaved,
    /// Sent after the stop reply when the closed gate was written down but the counts of what
    /// the stop dropped were not.
    StopCountUnsaved,
    /// The reply to a resume word at an open gate.
    AlreadyOpen,
    /// The reply when a resume word opened the gate: what the stops had dropped.
    Resumed {
        sends: u64,
        notices: u64,
        calls: u64,
    },
    /// [`Text::Resumed`] while a DM about something the person asked to be told of is still to come
    /// (kureha#359): those are sent all the same.
    ResumedReminders {
        sends: u64,
        notices: u64,
        calls: u64,
    },
    /// The reply when the open gate could not be written down: it stays closed.
    ResumeFailed,
    /// What a working note is edited to when its work ends.
    NoteDone,
    NoteFailed,
    NoteStopped,
    /// The reply when the model failed; the reason goes to the log, not here.
    ModelFailed,
    /// The reply when the day's cap of model calls is used up.
    CapReached {
        cap: u32,
    },
    /// Sent once when a source has been unreadable for `minutes` minutes; `error` is the text
    /// kureha got.
    SourceUnreadable {
        minutes: u64,
        error: String,
    },
    /// Sent once when a source that was reported unreadable reads again.
    SourceRecovered {
        pending: usize,
    },
    /// Sent once when the mail folder has been unreadable for `minutes` minutes; `error` names
    /// the setting.
    MailUnreadable {
        minutes: u64,
        error: String,
    },
    /// Sent once when the mail folder that was reported unreadable reads again.
    MailRecovered,
    /// The same for one of several mail folders (kureha#231).
    MailFolderRecovered {
        folder: String,
    },
    /// The line of the morning list saying how many threads are not judged because no model call
    /// is left for mail today (kureha#228).
    MailUnjudged {
        n: usize,
    },
    PendingHead {
        new: usize,
    },
    /// The heading when no entry carries a count to order by.
    PendingHeadUnordered {
        new: usize,
    },
    /// The heading of the DM: how many entries are new, how many are pending in all (the entries
    /// the list holds), and how the list is ordered.
    PendingHeadCounted {
        new: usize,
        total: usize,
    },
    /// The same when no entry carries a count to order by.
    PendingHeadCountedUnordered {
        new: usize,
        total: usize,
    },
    /// The heading of the morning list: how many entries it holds (those not put off), ordered.
    MorningHead {
        total: usize,
    },
    /// The same when no entry carries a count to order by.
    MorningHeadUnordered {
        total: usize,
    },
    PendingMore {
        n: usize,
    },
    PendingFooter,
    /// The label of the button that puts a DM's new entries off for an hour.
    LaterHourLabel,
    /// The label of the button that puts them off to 9:00 the next day.
    LaterMorningLabel,
    /// The answer to a put-off press: how many entries, and when they come back (in the
    /// person's time zone).
    LaterMade {
        n: usize,
        at: String,
    },
    /// The answer to a press on a DM none of whose entries is still pending.
    LaterGone,
    /// The answer while the source is turned off, or not read again since (`store::away`).
    LaterAway,
    /// The answer when the put-off could not be written down; the reason goes to the log.
    LaterFailed,
    /// The label of the button that takes a mail off the needs-reply list (kureha#229).
    NoReplyLabel,
    /// The first line of the DM that returns a put-off entry.
    ReturnedHead,
    /// The link that opens the localhost page, once; the page words ask for a new one.
    PageLink {
        url: String,
    },
    /// The answer to a page word when the page is not running.
    PageUnavailable,
    /// [`Text::PageLink`] when `KUREHA_PAGE_PORT` is set, so another machine may open it.
    PageLinkForwarded {
        url: String,
    },
    /// The page's port is taken by another program (kureha#261).
    PagePortTaken {
        page: &'static str,
        port: u16,
    },
    /// The same for the approval page, whose drafts still come by DM.
    PagePortTakenApproval {
        page: &'static str,
        port: u16,
    },
    /// The same for a page whose proposals stop until it opens.
    PagePortTakenProposals {
        page: &'static str,
        port: u16,
    },
    /// `KUREHA_PAGE_PORT` does not read.
    PagePortWrong,
}

impl Text {
    fn name(&self) -> &'static str {
        match self {
            Text::Working => "working",
            Text::Closed => "closed",
            Text::UnknownButton => "unknown_button",
            Text::OldButton => "old_button",
            Text::StopLabel => "stop_label",
            Text::AlreadyStopped => "already_stopped",
            Text::AlreadyStoppedLeft { .. } => "already_stopped_left",
            Text::Stopped { .. } => "stopped",
            Text::StoppedLeft { .. } => "stopped_left",
            Text::StopDropUnsaved { .. } => "stop_drop_unsaved",
            Text::StopGateUnsaved => "stop_gate_unsaved",
            Text::StopCountUnsaved => "stop_count_unsaved",
            Text::AlreadyOpen => "already_open",
            Text::Resumed { .. } => "resumed",
            Text::ResumedReminders { .. } => "resumed_reminders",
            Text::ResumeFailed => "resume_failed",
            Text::NoteDone => "note_done",
            Text::NoteFailed => "note_failed",
            Text::NoteStopped => "note_stopped",
            Text::ModelFailed => "model_failed",
            Text::CapReached { .. } => "cap_reached",
            Text::SourceUnreadable { .. } => "source_unreadable",
            Text::SourceRecovered { .. } => "source_recovered",
            Text::MailUnreadable { .. } => "mail_unreadable",
            Text::MailRecovered => "mail_recovered",
            Text::MailFolderRecovered { .. } => "mail_folder_recovered",
            Text::MailUnjudged { .. } => "mail_unjudged",
            Text::PendingHead { .. } => "pending_head",
            Text::PendingHeadUnordered { .. } => "pending_head_unordered",
            Text::PendingHeadCounted { .. } => "pending_head_counted",
            Text::PendingHeadCountedUnordered { .. } => "pending_head_counted_unordered",
            Text::MorningHead { .. } => "morning_head",
            Text::MorningHeadUnordered { .. } => "morning_head_unordered",
            Text::PendingMore { .. } => "pending_more",
            Text::PendingFooter => "pending_footer",
            Text::LaterHourLabel => "later_hour_label",
            Text::LaterMorningLabel => "later_morning_label",
            Text::LaterMade { .. } => "later_made",
            Text::LaterGone => "later_gone",
            Text::LaterAway => "later_away",
            Text::LaterFailed => "later_failed",
            Text::NoReplyLabel => "no_reply_label",
            Text::ReturnedHead => "returned_head",
            Text::PageLink { .. } => "page_link",
            Text::PageUnavailable => "page_unavailable",
            Text::PageLinkForwarded { .. } => "page_link_forwarded",
            Text::PagePortTaken { .. } => "page_port_taken",
            Text::PagePortTakenApproval { .. } => "page_port_taken_approval",
            Text::PagePortTakenProposals { .. } => "page_port_taken_proposals",
            Text::PagePortWrong => "page_port_wrong",
        }
    }

    fn holes(&self) -> Vec<(&'static str, String)> {
        match self {
            Text::Closed => vec![("resume_words", resume_words_quoted())],
            Text::OldButton => vec![("page_words", page_words_quoted())],
            Text::PageLink { url } | Text::PageLinkForwarded { url } => {
                vec![("page_words", page_words_quoted()), ("url", url.clone())]
            }
            Text::PagePortTaken { page, port }
            | Text::PagePortTakenApproval { page, port }
            | Text::PagePortTakenProposals { page, port } => {
                vec![("page", page.to_string()), ("port", port.to_string())]
            }
            Text::Stopped { cancelled, asked } => {
                vec![
                    ("cancelled", cancelled.to_string()),
                    ("asked", asked.to_string()),
                    ("resume_words", resume_words_quoted()),
                ]
            }
            Text::StoppedLeft {
                cancelled,
                asked,
                left,
            } => vec![
                ("cancelled", cancelled.to_string()),
                ("asked", asked.to_string()),
                ("left", left.to_string()),
                ("resume_words", resume_words_quoted()),
            ],
            Text::AlreadyStoppedLeft { left, pids } => vec![
                ("left", left.to_string()),
                (
                    "pids",
                    pids.iter()
                        .map(i32::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
            ],
            Text::Resumed {
                sends,
                notices,
                calls,
            }
            | Text::ResumedReminders {
                sends,
                notices,
                calls,
            } => vec![
                ("sends", sends.to_string()),
                ("notices", notices.to_string()),
                ("calls", calls.to_string()),
            ],
            Text::PendingHead { new } | Text::PendingHeadUnordered { new } => {
                vec![("new", new.to_string())]
            }
            Text::PendingHeadCounted { new, total }
            | Text::PendingHeadCountedUnordered { new, total } => {
                vec![("new", new.to_string()), ("total", total.to_string())]
            }
            Text::MorningHead { total } | Text::MorningHeadUnordered { total } => {
                vec![("total", total.to_string())]
            }
            Text::PendingMore { n } | Text::StopDropUnsaved { n } | Text::MailUnjudged { n } => {
                vec![("n", n.to_string())]
            }
            Text::CapReached { cap } => vec![("cap", cap.to_string())],
            Text::SourceUnreadable { minutes, error } | Text::MailUnreadable { minutes, error } => {
                vec![("minutes", minutes.to_string()), ("error", error.clone())]
            }
            Text::MailFolderRecovered { folder } => vec![("folder", folder.clone())],
            Text::SourceRecovered { pending } => vec![("pending", pending.to_string())],
            Text::Working => vec![("stop_words", stop_words_quoted())],
            Text::LaterMade { n, at } => vec![("n", n.to_string()), ("at", at.clone())],
            _ => Vec::new(),
        }
    }

    /// The text in the person's language.
    pub fn render(&self) -> String {
        fill(self.name(), &self.holes())
    }

    /// Whether `line` is a rendering of [`Text::MailUnjudged`].
    pub(super) fn is_mail_unjudged(line: &str) -> bool {
        matches(template("mail_unjudged"), line)
    }
}

fn template(name: &str) -> &'static str {
    TABLE
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("no text named {name}"))
        .ja
}

fn fill(name: &str, holes: &[(&str, String)]) -> String {
    filled(template(name), holes)
}

/// The template `ja` with its holes filled.
pub(super) fn filled(ja: &str, holes: &[(&str, String)]) -> String {
    // One pass over the template: a value is never read again as a hole, whatever it holds.
    let mut rest = ja;
    let mut out = String::new();
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        let hole = &rest[open + 1..open + close];
        out.push_str(&rest[..open]);
        match holes.iter().find(|(h, _)| *h == hole) {
            Some((_, value)) => out.push_str(value),
            None => out.push_str(&rest[open..=open + close]),
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

/// Which text a stop reply is: from what the stop found and how many waiting sends it dropped.
/// The same as [`stop_reply_naming`] with no pid known.
pub fn stop_reply(stopped: &Stopped, cancelled: usize) -> Text {
    stop_reply_naming(stopped, cancelled, &[])
}

/// Which text a stop reply is. `unconfirmed` holds the pids of the model processes not yet
/// reaped when the stop ended. "Already stopped" is said only when nothing is left unconfirmed;
/// a stop at a closed gate that still waits on processes names them.
pub fn stop_reply_naming(stopped: &Stopped, cancelled: usize, unconfirmed: &[i32]) -> Text {
    if !stopped.was_open && stopped.asked == 0 && cancelled == 0 {
        if stopped.left == 0 {
            Text::AlreadyStopped
        } else {
            Text::AlreadyStoppedLeft {
                left: stopped.left,
                pids: unconfirmed.to_vec(),
            }
        }
    } else if stopped.left > 0 {
        Text::StoppedLeft {
            cancelled,
            asked: stopped.asked,
            left: stopped.left,
        }
    } else {
        Text::Stopped {
            cancelled,
            asked: stopped.asked,
        }
    }
}

/// One line of the pending-list DM: the entry's place in the list, then its fields.
pub fn pending_line(n: usize, item: &Item) -> String {
    let p = &item.pending;
    let part = part_label(p.part);
    let line = fill(
        "pending_line",
        &[
            ("n", n.to_string()),
            ("part", part),
            ("id", p.id.to_string()),
            (
                "project",
                p.project
                    .clone()
                    .unwrap_or_else(|| template("absent").to_string()),
            ),
            (
                "task",
                p.task_id
                    .clone()
                    .unwrap_or_else(|| template("absent").to_string()),
            ),
            (
                "asked",
                p.age_s
                    .map_or_else(|| template("age_unknown").to_string(), ago),
            ),
        ],
    );
    // A count kureha cannot know is left out of the line, never printed as unknown.
    let mut line = line;
    if let Some(n) = item.affects {
        line.push_str("   ");
        line.push_str(&fill("pending_affects", &[("affects", n.to_string())]));
    }
    if let Some(n) = item.alone {
        line.push_str("   ");
        line.push_str(&fill("pending_alone", &[("alone", n.to_string())]));
    }
    // An entry with no usable heading keeps the line as it was.
    let Some(heading) = p.heading.as_deref().map(one_line).filter(|h| !h.is_empty()) else {
        return line;
    };
    fill(
        "pending_decide",
        &[
            ("line", line),
            ("heading", heading),
            (
                "recommended",
                p.recommended_answer
                    .as_deref()
                    .map(one_line)
                    .filter(|r| !r.is_empty())
                    .unwrap_or_else(|| template("absent").to_string()),
            ),
        ],
    )
}

/// The person's word for a part of makiba's screen.
fn part_label(part: &str) -> String {
    match part {
        "answer" => template("part_answer").to_string(),
        "merge" => template("part_merge").to_string(),
        "hand_merge" => template("part_hand_merge").to_string(),
        other => other.to_string(),
    }
}

/// Discord refuses message content over this many characters.
const MESSAGE_LIMIT: usize = 2000;

/// The DM that returns a put-off entry: its heading, the entry's line and the footer saying
/// where answers are given, within [`MESSAGE_LIMIT`] characters (a long line is cut, with an
/// ellipsis).
pub fn returned_text(o: &Observation) -> String {
    let absent = || template("absent").to_string();
    let line = fill(
        "returned_line",
        &[
            ("part", part_label(&o.part)),
            ("id", o.source_id.to_string()),
            ("project", o.project.clone().unwrap_or_else(absent)),
            ("task", o.task_id.clone().unwrap_or_else(absent)),
        ],
    );
    let head = Text::ReturnedHead.render();
    let foot = Text::PendingFooter.render();
    // Two line breaks join the three parts.
    let room = MESSAGE_LIMIT - head.chars().count() - foot.chars().count() - 2;
    let line = if line.chars().count() > room {
        let mut cut: String = line.chars().take(room - 1).collect();
        cut.push('…');
        cut
    } else {
        line
    };
    format!("{head}\n{line}\n{foot}")
}

/// `line` with the model's checked "why now" under it, cut to one line; an empty one adds
/// nothing.
pub fn with_why(line: String, why: &str) -> String {
    let why = one_line(why);
    if why.is_empty() {
        return line;
    }
    format!("{line}\n{}", fill("pending_why", &[("why", why)]))
}

/// The longest a heading or recommendation is shown, in characters.
const SHOWN: usize = 80;

/// `s` as one trimmed line: every run of white space is one space, and a long text is cut.
fn one_line(s: &str) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > SHOWN {
        let mut cut: String = joined.chars().take(SHOWN - 1).collect();
        cut.push('…');
        cut
    } else {
        joined
    }
}

/// The text `name` for the layout, which alone fills it with words it has escaped.
pub(super) fn laid(name: &str, holes: &[(&str, String)]) -> String {
    fill(name, holes)
}

pub(super) fn ago(s: i64) -> String {
    let (name, n) = match s.max(0) {
        s if s < 60 => ("ago_seconds", s),
        s if s < 3600 => ("ago_minutes", s / 60),
        s if s < 86400 => ("ago_hours", s / 3600),
        s => ("ago_days", s / 86400),
    };
    fill(name, &[("n", n.to_string())])
}

/// Whether `text` is a rendering of the template `ja`: its literal parts in order, each hole
/// filled with something. For tests of what was sent.
pub fn matches(ja: &str, text: &str) -> bool {
    let mut segments = Vec::new();
    let mut rest = ja;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        segments.push(&rest[..open]);
        rest = &rest[open + close + 1..];
    }
    segments.push(rest);
    let (first, tail) = segments.split_first().unwrap();
    let Some(mut at) = text.strip_prefix(first) else {
        return false;
    };
    let Some((last, middle)) = tail.split_last() else {
        return at.is_empty();
    };
    for seg in middle {
        let Some(i) = at.find(seg) else {
            return false;
        };
        at = &at[i + seg.len()..];
    }
    at.len() >= last.len() && at.ends_with(last)
}

/// Whether `text` is a rendering of some whole-message table entry.
pub fn is_from_table(text: &str) -> bool {
    TABLE.iter().any(|e| matches(e.ja, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_that_left_a_child_unconfirmed_says_so() {
        let stopped = Stopped {
            was_open: true,
            asked: 1,
            left: 1,
        };
        let text = stop_reply(&stopped, 2);
        assert_eq!(
            text,
            Text::StoppedLeft {
                cancelled: 2,
                asked: 1,
                left: 1
            }
        );
        let ja = text.render();
        assert!(ja.contains("2件取り消し"), "{ja}");
        assert!(ja.contains("1件は時間内に確認できませんでした"), "{ja}");
        assert!(is_from_table(&ja));
    }

    #[test]
    fn a_value_that_looks_like_a_hole_is_not_filled_again() {
        let text = fill(
            "pending_line",
            &[
                ("n", "1".into()),
                ("part", "回答".into()),
                ("id", "2".into()),
                ("project", "{task}".into()),
                ("task", "{asked}".into()),
                ("asked", "1分前".into()),
                ("affects", "1".into()),
                ("alone", "1".into()),
            ],
        );
        assert!(
            text.starts_with("1. 回答 #2 {task} {asked}   依頼: 1分前"),
            "{text}"
        );
    }

    #[test]
    fn a_second_stop_is_already_stopped() {
        let stopped = Stopped {
            was_open: false,
            asked: 0,
            left: 0,
        };
        assert_eq!(stop_reply(&stopped, 0), Text::AlreadyStopped);
    }

    #[test]
    fn the_matcher_needs_the_literal_parts_in_order() {
        assert!(matches("a{x}b{y}c", "a1b2c"));
        assert!(!matches("a{x}b{y}c", "a1c2b"));
        assert!(!matches("a{x}b", "b"));
        assert!(matches("abc", "abc"));
        assert!(!matches("abc", "abcd"));
    }
}
