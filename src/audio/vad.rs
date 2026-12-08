/// Root-mean-square level of a frame, normalised to 0.0..=1.0.
pub fn rms(frame: &[i16]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let sum: f64 = frame
        .iter()
        .map(|&s| {
            let x = f64::from(s) / 32768.0;
            x * x
        })
        .sum();
    (sum / frame.len() as f64).sqrt() as f32
}

/// Energy-based speech check: true when the frame's RMS reaches `threshold`.
pub fn is_speech(frame: &[i16], threshold: f32) -> bool {
    rms(frame) >= threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_of_silence_is_zero() {
        assert_eq!(rms(&[0; 320]), 0.0);
    }

    #[test]
    fn rms_of_full_scale_is_near_one() {
        let frame: Vec<i16> = (0..320)
            .map(|i| if i % 2 == 0 { 32767 } else { -32767 })
            .collect();
        assert!(rms(&frame) > 0.99);
    }

    #[test]
    fn threshold_separates_speech_from_noise() {
        assert!(is_speech(&[3000; 320], 0.015));
        assert!(!is_speech(&[100; 320], 0.015));
    }
}
