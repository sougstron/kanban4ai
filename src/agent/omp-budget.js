// The launcher supplies budget and previous (completed runs) above this module.
export default function (omp) {
  let fresh = previous;
  let notified = 0;
  omp.on('message_end', ({ message }) => {
    if (message.role === 'assistant') fresh += message.usage?.input ?? 0;
  });
  omp.on('tool_result', ({ content }) => {
    const percent = Math.floor(fresh * 100 / budget);
    const level = percent >= 100 ? 100 : percent >= 70 ? 70 : 0;
    if (level <= notified) return;
    notified = level;
    const action = level === 100
      ? 'In your summary report progress, remaining work and why more input was needed.'
      : 'Stop broad exploration; use targeted reads only.';
    const text = `Kanban fresh input: ${fresh}/${budget} (${percent}%). ${action} Never skip required checks.`;
    return { content: [...content, { type: 'text', text }] };
  });
}
