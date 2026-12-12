/*
 * The audio thread's part of a recording: the microphone's input, mixed to
 * one channel, handed to the page in pieces of about 43 ms (2048 frames at
 * 48 kHz): at a stop, what is left of the last piece is all that is lost.
 * Nothing is played: the output stays silent. Built as a file of its own
 * (`?worker&url`), so it loads from the page's origin under its script
 * policy.
 */

// A module, so that the declarations below stay in it.
export {};

// The audio worklet scope, which TypeScript's DOM library does not describe.
declare const sampleRate: number;
declare function registerProcessor(name: string, processor: new () => AudioWorkletProcessorLike): void;
declare abstract class AudioWorkletProcessorLike {
  readonly port: MessagePort;
  abstract process(inputs: Float32Array[][], outputs: Float32Array[][]): boolean;
}
declare const AudioWorkletProcessor: typeof AudioWorkletProcessorLike;

/** Frames a piece holds before it is posted. */
const PIECE = 2048;

class CaptureProcessor extends AudioWorkletProcessor {
  private piece = new Float32Array(PIECE);
  private filled = 0;

  override process(inputs: Float32Array[][]): boolean {
    const channels = inputs[0] ?? [];
    const first = channels[0];
    if (!first) return true;
    for (let i = 0; i < first.length; i++) {
      let sum = 0;
      for (const channel of channels) sum += channel[i] ?? 0;
      this.piece[this.filled++] = sum / channels.length;
      if (this.filled === PIECE) {
        this.port.postMessage({ samples: this.piece, rate: sampleRate }, [this.piece.buffer]);
        this.piece = new Float32Array(PIECE);
        this.filled = 0;
      }
    }
    return true;
  }
}

registerProcessor("droppen-voice-capture", CaptureProcessor);
