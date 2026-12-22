// Minimal provider responses for the real clients. A turn is either a fixed
// text reply or a single, predetermined tool call: a shell command, or a new file
// written as { file, content }.
let calls = 0
const edit = {
  claude: ({ file, content }) => ({ name: 'Write', input: { file_path: file, content } }),
  pi: ({ file, content }) => ({ name: 'write', input: { path: file, content } }),
}
export function stream(res, agent, model, text, call) {
  const id = 'call_' + ++calls
  res.writeHead(200, { 'Content-Type': 'text/event-stream' })
  const send = (type, data) => res.write(`event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`)
  if (agent === 'codex') {
    const response = { id: 'resp_test', object: 'response', model, status: 'in_progress' }
    const item = call
      ? { type: 'function_call', id: 'fc_test', name: 'exec_command', call_id: id, arguments: '' }
      : { type: 'message', id: 'msg_test', role: 'assistant', status: 'in_progress', content: [] }
    const index = { item_id: item.id, output_index: 0 }
    send('response.created', { response })
    send('response.output_item.added', { output_index: 0, item })
    if (call) {
      // This model has no patch tool. Codex runs the patch itself when a command is one.
      const cmd = !call.file ? call :
        `apply_patch <<'EOF'\n*** Begin Patch\n*** Add File: ${call.file}\n+${call.content}\n*** End Patch\nEOF`
      item.arguments = JSON.stringify({ cmd, login: false })
      send('response.function_call_arguments.delta', { ...index, delta: item.arguments })
    } else {
      const part = { type: 'output_text', text: '', annotations: [] }
      send('response.content_part.added', { ...index, content_index: 0, part })
      send('response.output_text.delta', { ...index, content_index: 0, delta: text })
      item.content.push({ ...part, text })
      item.status = 'completed'
    }
    send('response.output_item.done', { output_index: 0, item })
    send('response.completed', { response: { ...response, output: [item], status: 'completed' } })
  } else {
    const usage = { input_tokens: 10, output_tokens: 3 }
    const message = { id: 'msg_test', type: 'message', role: 'assistant', model, content: [], usage }
    const { name, input } = call?.file ? edit[agent](call) :
      { name: agent === 'pi' ? 'bash' : 'Bash', input: { command: call } }
    const content_block = call
      ? { type: 'tool_use', id: 'toolu_' + id, name, input: {} }
      : { type: 'text', text: '' }
    const delta = call
      ? { type: 'input_json_delta', partial_json: JSON.stringify(input) }
      : { type: 'text_delta', text }
    send('message_start', { message })
    send('content_block_start', { index: 0, content_block })
    send('content_block_delta', { index: 0, delta })
    send('content_block_stop', { index: 0 })
    send('message_delta', { delta: { stop_reason: call ? 'tool_use' : 'end_turn' }, usage })
    send('message_stop')
  }
  res.end()
}
