export type Codec = 'pcmu' | 'pcma';

export function encodeSample(sample: number, codec: Codec) {
  const pcm = Math.round(Math.max(-1, Math.min(1, sample)) * 32767);
  if (codec === 'pcmu') {
    const magnitude = Math.min(32635, Math.abs(pcm)) + 132;
    const segment = 24 - Math.clz32(magnitude);
    const value = (segment << 4) | ((magnitude >> (segment + 3)) & 15);
    return value ^ (pcm < 0 ? 0x7f : 0xff);
  }
  const magnitude = pcm < 0 ? -pcm - 1 : pcm;
  const segment = Math.max(0, 24 - Math.clz32(magnitude));
  const value = (segment << 4) | ((magnitude >> Math.max(4, segment + 3)) & 15);
  return value ^ (pcm < 0 ? 0x55 : 0xd5);
}

export function packetizer(sampleRate: number, codec: Codec, send: (packet: Uint8Array<ArrayBuffer>) => void) {
  let phase = 0, sum = 0, count = 0, index = 0;
  let packet = new Uint8Array(320);
  return (samples: Float32Array) => {
    for (const sample of samples) {
      sum += sample;
      count++;
      phase += 8000;
      if (phase >= sampleRate) {
        phase -= sampleRate;
        packet[index++] = encodeSample(sum / count, codec);
        sum = count = 0;
        if (index === packet.length) {
          send(packet);
          index = 0;
          packet = new Uint8Array(320);
        }
      }
    }
  };
}
