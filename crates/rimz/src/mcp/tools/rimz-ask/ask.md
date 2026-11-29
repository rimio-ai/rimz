Mark that your turn ends waiting on the user: a choice that is theirs, a fact you cannot look up, a go-ahead you need. Finish what does not need the answer, then write the whole question in your final reply, with the context needed to answer it cold: the user may come back to it hours later, from other work. Call this with a one-sentence `brief` and end your turn. Your card shows you asking until the user replies in your pane, and the reply arrives as your next prompt.

Any reply from the user closes the ask, even one that is not the answer. When the user asks you to explain an option instead, explain it, and call this again in that turn while the decision still waits on them.

Messages from agents, subagent reports, and waits still reach you while you ask. When one of them settles the question, call `stop` with this ask's id and go on without the user.

If your provider also has a question picker, use it only for one short pick that its own text explains in full and that no earlier turn discussed. A question that needs paragraphs, holds several decisions, or follows a request to explain goes through this tool. Never use both for one question.

A failed or interrupted turn drops the mark, and a second call replaces the first. It holds the user's attention, so never call it for a question you can settle yourself, one for another agent (use `message`), or a reply that only offers more work.
