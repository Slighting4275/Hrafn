(includeTranscript => {
  const legacy = document.querySelectorAll('[data-message-author-role]');
  const messages = legacy.length
    ? legacy
    : document.querySelectorAll('[data-content-search-unit-key]');

  function author(message) {
    if (legacy.length) return message.getAttribute('data-message-author-role');
    const key = message.getAttribute('data-content-search-unit-key');
    return key.slice(key.lastIndexOf(':') + 1);
  }

  function text(message) {
    return message.innerText.replace(/^\s*(ChatGPT|You)\s+said:\s*/i, '').trim();
  }

  if (includeTranscript) {
    const transcript = [];
    for (const message of messages) {
      const role = author(message);
      if (legacy.length || role === 'user' || role === 'assistant') {
        transcript.push({ role, text: text(message) });
      }
    }
    return transcript;
  }

  let assistantCount = 0;
  let latest;
  for (const message of messages) {
    if (author(message) === 'assistant') {
      assistantCount++;
      latest = message;
    }
  }
  return { assistantCount, last: latest ? text(latest) : '' };
})
