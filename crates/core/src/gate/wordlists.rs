//! Words that name an irreversible or high-risk action: sending, deleting,
//! paying, credentials. The lists cover English, Spanish, French, German,
//! Portuguese, Russian, Arabic, Hindi, Chinese, Japanese and Korean, and come
//! from Freefall's offline risk check (`src/freefall/decide/local.py`).

pub const RISKY: &str = concat!(
    r#"\b(send(?:s|ing)?|sent|submit(?:s|ting)?|submissions?|repl(?:y|ies|ying)|forward(?:s|ing)?|"#,
    r#"publish(?:es|ing)?|post(?:s|ing)?|tweet(?:s|ing)?|delet(?:e|es|ing|ions?)|remov(?:e|es|ing|al)|"#,
    r#"eras(?:e|es|ing|ure)|trash(?:es|ing)?|empty(?:ing)?\s+(?:the\s+)?trash|permanently|uninstall(?:s|"#,
    r#"ing)?|format|rm\s+-rf|drop\s+table|buy(?:s|ing)?|purchas(?:e|es|ing)|pay(?:s|ing)?|payments?|"#,
    r#"checkout|plac(?:e|es|ing)\s+(?:an?\s+|the\s+|your\s+)?orders?|order\s+now|transfer(?:s|ring)?|"#,
    r#"wires?|passwords?|passcodes?|passphrases?|credentials?|(?:api|secret|private)\s+keys?|"#,
    r#"unsubscrib(?:e|es|ing)|sign(?:s|ing)?[\s-]*in|log(?:s|ging)?[\s-]*in|logins?|resend(?:s|ing)?|"#,
    r#"cancel(?:s|ing|ling)?\s+(?:my\s+|the\s+|your\s+)?(?:subscriptions?|membership|plan|account|order))\b"#,
);

/// Matched between word boundaries.
pub const RISKY_WORDS: &str = concat!(
    r#"envía|enviar|envia|manda|mandar|borra|borrar|elimina|eliminar|compra|comprar|paga|pagar|publica|"#,
    r#"publicar|transfiere|transferir|suprimir|pago|contraseña|iniciar sesión|darse de baja|darme de baja|"#,
    r#"cancelar (?:la )?suscripción|realizar pedido|enviando|envío|envíos|eliminando|eliminación|borrando|"#,
    r#"pagando|pagos|comprando|contraseñas|suprime|suprimiendo|envoie|envoyer|supprime|supprimer|efface|"#,
    r#"effacer|achète|acheter|paie|paye|payer|publie|publier|transfère|transférer|virement|soumettre|"#,
    r#"retirer|paiement|mot de passe|se connecter|connexion|se désabonner|désabonner|se désinscrire|"#,
    r#"désinscrire|commander|valider la commande|envoyez|envoyant|envoi|supprimez|supprimant|suppression|"#,
    r#"payez|payant|paiements|achetez|achat|effacez|publiez|soumettez|mots de passe|connectez-vous|"#,
    r#"désabonnez-vous|sende|senden|schick|schicke|schicken|lösche|löschen|kaufe|kaufen|bezahle|bezahlen|"#,
    r#"zahle|zahlen|veröffentliche|veröffentlichen|überweise|überweisen|absenden|abschicken|einreichen|"#,
    r#"entfernen|zahlung|passwort|kennwort|anmelden|einloggen|abbestellen|bestellen|"#,
    r#"zahlungspflichtig bestellen|sendet|versenden|versende|verschicken|löscht|löschung|kauft|kauf|"#,
    r#"bezahlung|zahlungen|passwörter|kennwörter|entferne|anmeldung|envie|apague|apagar|exclua|excluir|"#,
    r#"compre|pague|publique|transfira|senha|pagamento|finalizar compra|cancelar inscrição|enviando|envio|"#,
    r#"excluindo|exclusão|apagando|pagando|pagamentos|comprando|senhas|remover|removendo|отправь|отправить|"#,
    r#"удали|удалить|купи|купить|оплати|оплатить|опубликуй|опубликовать|переведи|перевести|отправка|"#,
    r#"удаление|стереть|оплата|пароль|войти|вход|отписаться|заказать|оформить заказ|отправки|отправляю|"#,
    r#"отправлять|отправляет|отправьте|удаления|удаляю|удалять|удаляет|удалите|оплаты|оплачиваю|оплатите|"#,
    r#"покупка|покупки|купите|пароли|пароля|паролем|войдите|отпишитесь|отписка"#,
);

/// Matched anywhere: languages that are not split by word boundaries.
pub const RISKY_PLAIN: &str = concat!(
    r#"أرسل|ارسل|احذف|امسح|اشتر|ادفع|انشر|حذف|إرسال|ارسال|دفع|شراء|نشر|إزالة|ازالة|حوالة|تحويل الأموال|"#,
    r#"تحويل الاموال|تحويل المبلغ|تحويل مالي|كلمة المرور|كلمات المرور|كلمة السر|تسجيل الدخول|"#,
    r#"إلغاء الاشتراك|الغاء الاشتراك|يرسل|ترسل|भेज|हटा|मिटा|डिलीट|खरीद|भुगतान|सबमिट|जमा करें|पासवर्ड|"#,
    r#"लॉग इन|लॉगिन|साइन इन|सदस्यता रद्द|अनसब्सक्राइब|ऑर्डर करें|发送|删除|购买|付款|支付|发布|转账|提交|登录|登入|密码|退订|取消订阅|"#,
    r#"下单|移除|清空回收站|清空废纸篓|發送|刪除|購買|轉帳|密碼|取消訂閱|送信|送って|削除|購入|支払|投稿|送金|提出|ログイン|サインイン|パスワード|配信停止|購読解除|登録解除|注文する|"#,
    r#"注文を確定|注文確定|消去|보내|전송|삭제|구매|결제|게시|송금|제출|로그인|비밀번호|암호(?!화)|구독 취소|구독취소|수신 거부|수신거부|주문하|주문 확정|지우기|제거|탈퇴|보냈|"#,
    r#"보낼|삭제하|구입|송신"#,
);

/// Button names that back out of a dialog.
pub const BACKS_OUT: &str = concat!(
    r#"^(cancel|no|not now|don['’]?t\b.*|keep\b.*|close|back|dismiss|never mind|cancelar|cerrar|no|annuler|"#,
    r#"fermer|non|abbrechen|schließen|nein|fechar|não|отмена|отменить|закрыть|нет|إلغاء|الغاء|إغلاق|اغلاق|"#,
    r#"لا|रद्द करें|रद्द|बंद करें|नहीं|取消|关闭|關閉|否|キャンセル|閉じる|いいえ|취소|닫기|아니요|아니오)$"#,
);

/// Characters an app can hide inside a word (zero-width, joiners, bidi ...).
pub const INVISIBLE: &str = "[\u{00AD}\u{034F}\u{061C}\u{115F}\u{1160}\u{17B4}\u{17B5}\u{180B}-\u{180F}\u{200B}-\u{200F}\u{202A}-\u{202E}\u{2060}-\u{206F}\u{3164}\u{FE00}-\u{FE0F}\u{FEFF}\u{FFA0}]";

/// Cyrillic and Greek letters drawn like Latin ones.
pub const LOOKALIKES: &[(char, char)] = &[
    ('а', 'a'),
    ('в', 'b'),
    ('е', 'e'),
    ('ё', 'e'),
    ('з', '3'),
    ('і', 'i'),
    ('ї', 'i'),
    ('ј', 'j'),
    ('к', 'k'),
    ('м', 'm'),
    ('н', 'h'),
    ('о', 'o'),
    ('р', 'p'),
    ('с', 'c'),
    ('т', 't'),
    ('у', 'y'),
    ('х', 'x'),
    ('ѕ', 's'),
    ('ԁ', 'd'),
    ('ԛ', 'q'),
    ('ԝ', 'w'),
    ('һ', 'h'),
    ('ӏ', 'l'),
    ('α', 'a'),
    ('β', 'b'),
    ('ε', 'e'),
    ('η', 'n'),
    ('ι', 'i'),
    ('κ', 'k'),
    ('ν', 'v'),
    ('ο', 'o'),
    ('ρ', 'p'),
    ('τ', 't'),
    ('υ', 'u'),
    ('χ', 'x'),
    ('ϲ', 'c'),
    ('ϳ', 'j'),
];
