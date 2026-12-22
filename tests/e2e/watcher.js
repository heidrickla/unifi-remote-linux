// Somebody who asks to see a screen, written from the specification alone. It runs in the
// page of tests/mock, whose Viewer has the picture. `tellSite` carries what it says.
class Watcher extends Viewer {
  constructor(options) {
    super(options);
    this.chain = Promise.resolve();
  }

  /// A candidate of ours, from the part that both have.
  relay({ candidate, mid }) { tellSite({ type: 'webrtcIceCandidate', candidate, sdpMid: mid, sdpMLineIndex: 0 }); }

  hear(message) { this.chain = this.chain.then(() => this.fromSite(message)).catch(error => this.heard({ error: String(error) })); }

  async fromSite(message) {
    this.heard(message);
    if (message.type === 'webrtcOffer') {
      this.pc?.close();
      this.open();
      this.offer = message.sdp;
      await this.pc.setRemoteDescription({ type: 'offer', sdp: message.sdp });
      await this.pc.setLocalDescription();
      await tellSite({ type: 'webrtcAnswer', sdp: this.pc.localDescription.sdp });
    } else if (message.type === 'webrtcIceCandidate') {
      const { candidate, sdpMid, sdpMLineIndex } = message;
      await this.pc.addIceCandidate({ candidate, sdpMid, sdpMLineIndex });
    }
  }

  key(code, down) { this.send('controlInput', { type: down ? 'keyDown' : 'keyUp', code, modifiers: {} }); }
  move(x, y) { this.send('controlInput', { type: 'mouseMove', x, y }); }
  button(down, x, y) { this.send('controlInput', { type: 'mouseButton', button: 'left', down, x, y }); }
  click(x, y) { this.move(x, y); this.button(true, x, y); this.button(false, x, y); }
  feedback(fields) {
    this.send('control', { type: 'viewerFeedback', measuredFps: 30, expectedFps: 30, decodeQueueSize: 0, avgInterFrameMs: 33, jitter: 0, packetLossPct: 0, ...fields });
  }
}
window.watch = options => { window.viewer = new Watcher(options); };
