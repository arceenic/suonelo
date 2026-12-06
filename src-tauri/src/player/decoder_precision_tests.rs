use super::f32_to_i32_exact;
use crate::player::output::int_sample_to_f32;

#[test]
fn high_precision_float_intermediate_retains_normalized_amplitude_without_claiming_exactness() {
    for bits in [16_u8, 24, 25, 31, 32] {
        let quarter = 1_i32 << (bits - 3);
        assert_eq!(f32_to_i32_exact(0.25, bits), quarter);
        assert_eq!(f32_to_i32_exact(-0.25, bits), -quarter);
        assert_eq!(int_sample_to_f32(quarter, bits), 0.25);
        assert_eq!(int_sample_to_f32(-quarter, bits), -0.25);
    }
    assert_eq!(f32_to_i32_exact(-1.0, 32), i32::MIN);
    assert_eq!(f32_to_i32_exact(1.0, 32), i32::MAX);
    // f32 cannot distinguish this low bit at 32-bit source precision. Eligibility
    // stays false in the session contract despite correct full-scale normalization.
    let rounded = int_sample_to_f32(1_073_741_825, 32);
    assert_ne!(f32_to_i32_exact(rounded, 32), 1_073_741_825);
}
