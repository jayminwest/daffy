//! The topbar Feedback button and its modal dialog (`daffy-6995c2`).
//! Rendered on every authenticated dashboard page (`nav.is_some()`),
//! never on 401/403 login pages. Shows the build version badge inside the
//! dialog and posts `{page, category, message}` to same-origin `POST /feedback`.

use crate::html::escape;

/// The topbar button that opens `#feedback-modal`.
pub(in super::super) fn button() -> &'static str {
    "<button type=\"button\" id=\"feedback-open\" class=\"fb-btn\" \
     aria-haspopup=\"dialog\" aria-controls=\"feedback-modal\">Feedback</button>"
}

/// The Feedback `<dialog>` modal, pre-filled with the current `path` and
/// displaying the `version` badge (`<semver>-YYYY-Mon-DD`).
pub(in super::super) fn modal(path: &str, version: &str) -> String {
    let route = escape(path);
    let ver = escape(version);
    format!(
        "<dialog id=\"feedback-modal\" class=\"fb-modal\" aria-labelledby=\"feedback-title\">\n\
         <div class=\"fb-head\">\n\
           <div class=\"fb-head-left\">\n\
             <h2 id=\"feedback-title\">Send feedback</h2>\n\
             <span class=\"ver\" title=\"Daffy version\">{ver}</span>\n\
           </div>\n\
           <button type=\"button\" class=\"fb-close\" data-fb-close aria-label=\"Close feedback dialog\">&times;</button>\n\
         </div>\n\
         <form id=\"feedback-form\" class=\"fb-form\" method=\"post\" action=\"/feedback\">\n\
           <label class=\"fb-field\"><span>Page</span>\
             <input type=\"text\" id=\"feedback-page\" name=\"page\" value=\"{route}\" maxlength=\"512\" required></label>\n\
           <label class=\"fb-field\"><span>Category</span>\
             <select id=\"feedback-category\" name=\"category\">\
               <option value=\"ui\" selected>UI / Visual</option>\
               <option value=\"bug\">Bug</option>\
               <option value=\"feature\">Feature request</option>\
               <option value=\"other\">Other</option>\
             </select></label>\n\
           <label class=\"fb-field\"><span>Message</span>\
             <textarea id=\"feedback-message\" name=\"message\" rows=\"5\" maxlength=\"16384\" \
              placeholder=\"What looks off or could be better?\" required></textarea></label>\n\
           <p id=\"feedback-status\" class=\"fb-status\" role=\"status\" aria-live=\"polite\"></p>\n\
           <div class=\"fb-foot\">\n\
             <button type=\"button\" class=\"fb-cancel\" data-fb-close>Cancel</button>\n\
             <button type=\"submit\" id=\"feedback-submit\" class=\"fb-send\">Send feedback</button>\n\
           </div>\n\
         </form>\n\
         </dialog>\n"
    )
}
